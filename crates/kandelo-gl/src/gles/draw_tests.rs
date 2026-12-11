//! Vertex arrays over `FakeDevice` (GLES 2.0.25 §2.7-2.8): what the
//! draw-time staging copies (F6, F7), and the vertex array records the
//! driver encodes, only when they change.

use super::draw::{index_range, max_index};
use super::tests::{Gl, diags, ints};
use super::*;
use crate::kgpu::Call;
use core::ffi::c_char;
use kgpu_stream::{AttribPointer, buf, vtx};
use std::ffi::CString;
use std::string::{String, ToString};
use std::vec::Vec;

const VS: &str = "attribute vec4 a_pos; attribute vec2 a_uv; attribute float a_w;\n\
                  void main() { gl_Position = a_pos + vec4(a_uv, a_w, 0.0); }";
const FS: &str = "precision mediump float; void main() { gl_FragColor = vec4(1.0); }";

/// A current program whose attributes `a_pos`, `a_uv` and `a_w` are at
/// locations 0, 1 and 2; location 3 and up are consumed by nothing.
pub(super) fn program(g: &mut Gl) {
    let shader = |g: &mut Gl, kind, text: &str| {
        let s = create_shader(g, kind);
        let text = CString::new(text).unwrap();
        let ptr: *const c_char = text.as_ptr();
        unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
        compile_shader(g, s);
        s
    };
    let (v, f) = (shader(g, GL_VERTEX_SHADER, VS), shader(g, GL_FRAGMENT_SHADER, FS));
    let p = create_program(g);
    attach_shader(g, p, v);
    attach_shader(g, p, f);
    for (i, name) in ["a_pos", "a_uv", "a_w"].iter().enumerate() {
        let name = CString::new(*name).unwrap();
        unsafe { bind_attrib_location(g, p, i as GLuint, name.as_ptr()) };
    }
    link_program(g, p);
    use_program(g, p);
    assert_eq!(get_error(g), GL_NO_ERROR);
    // The surface's setup is submitted, so the tests see only their own.
    flush(g);
}

fn pointer(g: &mut Gl, index: GLuint, size: GLint, type_: GLenum, stride: GLsizei, ptr: usize) {
    state(g, |s| s.vertex_attrib_pointer(index, size, type_, false, stride, ptr)).unwrap();
}

fn enable(g: &mut Gl, index: GLuint, on: bool) {
    state(g, |s| s.enable_vertex_attrib_array(index, on)).unwrap();
}

/// A buffer bound to `GL_ARRAY_BUFFER` holding `bytes`.
pub(super) fn array_buffer(g: &mut Gl, bytes: &[u8]) -> GLuint {
    let mut name = 0;
    unsafe { gen_buffers(g, 1, &mut name) };
    state(g, |s| s.bind_buffer(GL_ARRAY_BUFFER, name)).unwrap();
    unsafe { buffer_data(g, GL_ARRAY_BUFFER, bytes.len() as GLsizeiptr, bytes.as_ptr().cast(), GL_STATIC_DRAW) };
    flush(g);
    name
}

/// What a draw of `count` vertices from `first` does before its draw
/// record: stage the arrays WebGL 2 cannot read, then encode what changed.
fn prepare(g: &mut Gl, first: u32, count: u32) -> Result<(), GLenum> {
    super::draw::prepare_arrays(g, "glDrawArrays", first, count, 1).unwrap()
}

/// The commands submitted since `from` log entries, flushing first.
pub(super) fn sent_since(g: &mut Gl, from: usize) -> Vec<Command> {
    flush(g);
    g.dev.log()[from..]
        .iter()
        .flat_map(|c| match c {
            Call::Submit { commands, .. } => commands.clone(),
            _ => Vec::new(),
        })
        .collect()
}

pub(super) fn floats(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

pub(super) fn attrib(index: u32, buffer: u32, size: i32, type_: u32, stride: i32, offset: u32) -> Command {
    Command::AttribPointer(AttribPointer { index, buffer, size, type_, normalized: false, stride, offset })
}

/// The executor buffer name a `BufferCreate` in `commands` gave, the
/// `n`th.
fn created(commands: &[Command], n: usize) -> u32 {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::BufferCreate { buffer } => Some(*buffer),
            _ => None,
        })
        .nth(n)
        .expect("a BufferCreate")
}

#[test]
fn client_array_overwritten_after_draw_is_not_seen() {
    // Review focus 2: the draw uses the client array as of the call; the
    // application may overwrite it as soon as the call returns.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let mut client: Vec<f32> = (0..12).map(|i| i as f32).collect();
    pointer(&mut g, 0, 4, GL_FLOAT, 0, client.as_ptr() as usize);
    enable(&mut g, 0, true);
    let from = g.dev.log().len();
    prepare(&mut g, 0, 3).unwrap();
    let original = floats(&client);
    client.fill(-1.0);
    let sent = sent_since(&mut g, from);
    let staging = created(&sent, 0);
    // Location 0's own staging buffer: a zero-filled store for vertices
    // 0..3, their 48 bytes at vertex 0, and a tight FLOAT array of it.
    assert_eq!(
        sent,
        [
            Command::BufferCreate { buffer: staging },
            Command::BufferData { buffer: staging, size: 48, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 },
            Command::BufferSubData { buffer: staging, offset: 0, size: 48, src: 0, src_offset: 0 },
            attrib(0, staging, 4, vtx::FLOAT, 16, 0),
            Command::AttribEnable { index: 0, enabled: true },
        ]
    );
    // A later draw of vertex 2 alone writes it where a draw from 2 reads
    // it, into the same store, with nothing else to change.
    client.copy_from_slice(&(100..112).map(|i| i as f32).collect::<Vec<_>>());
    let from = g.dev.log().len();
    prepare(&mut g, 2, 1).unwrap();
    let third = floats(&client[8..12]);
    client.fill(-2.0);
    drop(client);
    assert_eq!(sent_since(&mut g, from), [Command::BufferSubData { buffer: staging, offset: 32, size: 16, src: 0, src_offset: 0 }]);
    for _ in 0..3 {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        flush(&mut g);
    }
    let n = g.dev.reads().len();
    assert_eq!(g.dev.reads()[n - 2..], [original, third], "after the program's uploads");
    finish(&mut g);
    assert!(diags().is_empty());
}

#[test]
fn fixed_attributes_converted() {
    // F6: WebGL has no GL_FIXED, so the driver converts 16.16 values to
    // FLOAT as it stages them, from client memory or from the driver's
    // copy of a buffer.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let fixed = |v: f32| ((v * 65536.0) as i32).to_le_bytes();
    // Location 1: two components every 12 bytes (4 bytes of padding).
    let mut client = Vec::new();
    for v in 0..4 {
        client.extend(fixed(v as f32 + 0.5));
        client.extend(fixed(-(v as f32)));
        client.extend([0xEE; 4]);
    }
    pointer(&mut g, 1, 2, GL_FIXED, 12, client.as_ptr() as usize);
    enable(&mut g, 1, true);
    // Location 2: one component from a buffer at offset 4, updated by
    // sub-data, which the driver's copy follows.
    let mut stored = Vec::new();
    for v in [9.0f32, 1.25, 2.5, 3.75, 5.0] {
        stored.extend(fixed(v));
    }
    let name = array_buffer(&mut g, &stored);
    unsafe { buffer_sub_data(&mut g, GL_ARRAY_BUFFER, 8, 4, fixed(-6.0).as_ptr().cast()) };
    flush(&mut g);
    pointer(&mut g, 2, 1, GL_FIXED, 0, 4);
    enable(&mut g, 2, true);
    let exec = with_context(&mut g, |c, _| c.gl.buffer(name).exec()).unwrap().unwrap();
    let from = g.dev.log().len();
    let reads = g.dev.reads().len();
    prepare(&mut g, 1, 2).unwrap();
    let sent = sent_since(&mut g, from);
    let (uv, w) = (created(&sent, 0), created(&sent, 1));
    assert_eq!(
        sent,
        [
            // The FIXED buffer has no driver copy (Ruling F8b): it is read
            // back once, before anything is staged.
            Command::BufferRead { buffer: exec, offset: 0, size: 20, dst: 0 },
            Command::BufferCreate { buffer: uv },
            Command::BufferData { buffer: uv, size: 24, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 },
            Command::BufferSubData { buffer: uv, offset: 8, size: 16, src: 0, src_offset: 0 },
            attrib(1, uv, 2, vtx::FLOAT, 8, 0),
            Command::AttribEnable { index: 1, enabled: true },
            Command::BufferCreate { buffer: w },
            Command::BufferData { buffer: w, size: 12, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 },
            Command::BufferSubData { buffer: w, offset: 4, size: 8, src: 0, src_offset: 16 },
            attrib(2, w, 1, vtx::FLOAT, 4, 0),
            Command::AttribEnable { index: 2, enabled: true },
        ]
    );
    assert!(uv != exec && w != exec, "the FIXED buffer itself is never an array");
    // Vertices 1 and 2: (1.5, -1), (2.5, -2); and the buffer's -6.0 (the
    // sub-data) and 3.75.
    assert_eq!(g.dev.reads()[reads..], [floats(&[1.5, -1.0, 2.5, -2.0]), floats(&[-6.0, 3.75])]);
    finish(&mut g);
    assert!(diags().is_empty());
}

#[test]
fn buffer_arrays_webgl_refuses_are_staged_from_a_read_back_copy() {
    // WebGL 2 refuses a stride past 255 and an offset or stride that is
    // not a multiple of the type's size (WebGL 1.0 "Vertex Attribute Data
    // Stride", "Buffer Offset and Stride Requirements"); GLES 2.0 accepts
    // both, so the driver repacks such arrays. A buffer array WebGL takes
    // is the buffer itself.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let mut bytes = vec![0u8; 600];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = i as u8;
    }
    let name = array_buffer(&mut g, &bytes);
    let exec = with_context(&mut g, |c, _| c.gl.buffer(name).exec()).unwrap().unwrap();
    pointer(&mut g, 0, 4, GL_UNSIGNED_BYTE, 300, 0);
    pointer(&mut g, 1, 2, GL_SHORT, 0, 1);
    pointer(&mut g, 2, 1, GL_FLOAT, 8, 4);
    for i in 0..3 {
        enable(&mut g, i, true);
    }
    let from = g.dev.log().len();
    let reads = g.dev.reads().len();
    prepare(&mut g, 0, 2).unwrap();
    let sent = sent_since(&mut g, from);
    let (big, odd) = (created(&sent, 0), created(&sent, 1));
    assert_eq!(
        sent,
        [
            // One read back for both arrays of the buffer (Ruling F8b).
            Command::BufferRead { buffer: exec, offset: 0, size: 600, dst: 0 },
            Command::BufferCreate { buffer: big },
            Command::BufferData { buffer: big, size: 8, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 },
            Command::BufferSubData { buffer: big, offset: 0, size: 8, src: 0, src_offset: 0 },
            attrib(0, big, 4, vtx::UNSIGNED_BYTE, 4, 0),
            Command::AttribEnable { index: 0, enabled: true },
            Command::BufferCreate { buffer: odd },
            Command::BufferData { buffer: odd, size: 8, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 },
            Command::BufferSubData { buffer: odd, offset: 0, size: 8, src: 0, src_offset: 8 },
            attrib(1, odd, 2, vtx::SHORT, 4, 0),
            Command::AttribEnable { index: 1, enabled: true },
            attrib(2, exec, 1, vtx::FLOAT, 8, 4),
            Command::AttribEnable { index: 2, enabled: true },
        ]
    );
    assert_eq!(g.dev.reads()[reads..], [vec![0, 1, 2, 3, 44, 45, 46, 47], vec![1, 2, 3, 4, 5, 6, 7, 8]]);
    // An array past its buffer's store is never read: the draw's range
    // check (slice 4b Task 5) comes first, and staging refuses it.
    assert_eq!(prepare(&mut g, 1, 2), Err(GL_INVALID_OPERATION));
}

#[test]
fn disabled_array_uses_current_value() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let name = array_buffer(&mut g, &[0; 64]);
    let exec = with_context(&mut g, |c, _| c.gl.buffer(name).exec()).unwrap().unwrap();
    pointer(&mut g, 0, 4, GL_FLOAT, 0, 0);
    enable(&mut g, 0, true);
    // A disabled array's current value; and an enabled client array no
    // attribute of the program reads, which is neither staged nor enabled.
    state(&mut g, |s| s.vertex_attrib(1, [0.25, 0.5, -2.0, 1.0])).unwrap();
    let unread = [1.0f32; 16];
    pointer(&mut g, 5, 4, GL_FLOAT, 0, unread.as_ptr() as usize);
    enable(&mut g, 5, true);
    let from = g.dev.log().len();
    prepare(&mut g, 0, 4).unwrap();
    assert_eq!(
        sent_since(&mut g, from),
        [
            attrib(0, exec, 4, vtx::FLOAT, 16, 0),
            Command::AttribEnable { index: 0, enabled: true },
            Command::AttribCurrent { index: 1, value: [0.25, 0.5, -2.0, 1.0] },
        ]
    );
    // Disabling location 0 makes its current value what the draw reads:
    // still the initial (0, 0, 0, 1) the executor's array holds, so only
    // the disable is sent; a new value follows.
    enable(&mut g, 0, false);
    let from = g.dev.log().len();
    prepare(&mut g, 0, 4).unwrap();
    assert_eq!(sent_since(&mut g, from), [Command::AttribEnable { index: 0, enabled: false }]);
    state(&mut g, |s| s.vertex_attrib(0, [3.0, 0.0, 0.0, 1.0])).unwrap();
    let from = g.dev.log().len();
    prepare(&mut g, 0, 4).unwrap();
    assert_eq!(sent_since(&mut g, from), [Command::AttribCurrent { index: 0, value: [3.0, 0.0, 0.0, 1.0] }]);
    assert!(diags().is_empty());
}

#[test]
fn attrib_state_sent_only_when_changed() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let name = array_buffer(&mut g, &[0; 64]);
    let exec = with_context(&mut g, |c, _| c.gl.buffer(name).exec()).unwrap().unwrap();
    pointer(&mut g, 0, 2, GL_FLOAT, 0, 8);
    enable(&mut g, 0, true);
    let from = g.dev.log().len();
    prepare(&mut g, 0, 2).unwrap();
    assert_eq!(
        sent_since(&mut g, from),
        [attrib(0, exec, 2, vtx::FLOAT, 8, 8), Command::AttribEnable { index: 0, enabled: true }]
    );
    // Nothing changed: nothing is sent, however often.
    let from = g.dev.log().len();
    prepare(&mut g, 0, 2).unwrap();
    prepare(&mut g, 1, 1).unwrap();
    state(&mut g, |s| s.vertex_attrib(2, [0.0, 0.0, 0.0, 1.0])).unwrap();
    pointer(&mut g, 0, 2, GL_FLOAT, 8, 8);
    prepare(&mut g, 0, 2).unwrap();
    assert_eq!(sent_since(&mut g, from), []);
    // One change, one record.
    pointer(&mut g, 0, 2, GL_FLOAT, 16, 8);
    let from = g.dev.log().len();
    prepare(&mut g, 0, 2).unwrap();
    assert_eq!(sent_since(&mut g, from), [attrib(0, exec, 2, vtx::FLOAT, 16, 8)]);
    // Deleting the buffer reverts the array's binding to 0 (§2.9); the
    // application disables it, and an array of the same layout in a new
    // buffer is sent again.
    let from = g.dev.log().len();
    unsafe { delete_buffers(&mut g, 1, &name) };
    enable(&mut g, 0, false);
    prepare(&mut g, 0, 2).unwrap();
    assert_eq!(
        sent_since(&mut g, from),
        [Command::BufferDestroy { buffer: exec }, Command::AttribEnable { index: 0, enabled: false }]
    );
    let name = array_buffer(&mut g, &[0; 64]);
    let exec = with_context(&mut g, |c, _| c.gl.buffer(name).exec()).unwrap().unwrap();
    pointer(&mut g, 0, 2, GL_FLOAT, 16, 8);
    let from = g.dev.log().len();
    prepare(&mut g, 0, 2).unwrap();
    enable(&mut g, 0, true);
    prepare(&mut g, 0, 2).unwrap();
    let sent = sent_since(&mut g, from);
    assert_eq!(sent[sent.len() - 2..], [attrib(0, exec, 2, vtx::FLOAT, 16, 8), Command::AttribEnable { index: 0, enabled: true }]);
    assert!(diags().is_empty());
}

#[test]
fn staging_past_what_a_store_holds_is_out_of_memory() {
    // Review focus 5: a vertex range whose staging store would pass the
    // executor's largest store, or whose copy cannot be allocated, is
    // GL_OUT_OF_MEMORY, never a fault; nothing is encoded.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let client = [0f32; 16];
    pointer(&mut g, 0, 4, GL_FLOAT, 0, client.as_ptr() as usize);
    enable(&mut g, 0, true);
    let from = g.dev.log().len();
    assert_eq!(prepare(&mut g, buf::MAX_SIZE / 16, 1), Err(GL_OUT_OF_MEMORY));
    assert_eq!(prepare(&mut g, u32::MAX, u32::MAX), Err(GL_OUT_OF_MEMORY));
    format::fail_staging(2);
    assert_eq!(prepare(&mut g, 0, 1), Err(GL_OUT_OF_MEMORY));
    assert_eq!(sent_since(&mut g, from), []);
    // A draw of no vertices stages nothing.
    prepare(&mut g, 0, 0).unwrap();
    prepare(&mut g, 0, 1).unwrap();
}

#[test]
fn index_ranges_scan_the_indices() {
    // F7: the vertex range of an indexed draw comes from its indices.
    let bytes: Vec<u8> = [7u16, 2, 300, 2].iter().flat_map(|i| i.to_le_bytes()).collect();
    assert_eq!(index_range(GL_UNSIGNED_SHORT, &bytes, 4, false), Some((2, 300)));
    assert_eq!(max_index(GL_UNSIGNED_SHORT, &bytes, 2), Some(7));
    assert_eq!(index_range(GL_UNSIGNED_BYTE, &[9, 4, 255], 3, false), Some((4, 255)));
    // With restart on, the type's largest value names no vertex.
    assert_eq!(index_range(GL_UNSIGNED_BYTE, &[9, 4, 255], 3, true), Some((4, 9)));
    assert_eq!(index_range(GL_UNSIGNED_BYTE, &[255, 255], 2, true), None);
    let wide: Vec<u8> = [7u32, u32::MAX, 70_000].iter().flat_map(|i| i.to_le_bytes()).collect();
    assert_eq!(index_range(0x1405, &wide, 3, false), Some((7, u32::MAX)));
    assert_eq!(index_range(0x1405, &wide, 3, true), Some((7, 70_000)));
    assert_eq!(max_index(GL_UNSIGNED_BYTE, &[9, 4, 255], 2), Some(9));
    // No index; fewer indices than the count; a type GLES 2.0 lacks.
    assert_eq!(index_range(GL_UNSIGNED_BYTE, &[1], 0, false), None);
    assert_eq!(index_range(GL_UNSIGNED_SHORT, &bytes, 5, false), None);
    assert_eq!(index_range(GL_UNSIGNED_SHORT, &bytes[..7], 4, false), None);
    assert_eq!(index_range(GL_FLOAT, &bytes, 1, false), None);
}

/// How many `BufferRead` records and waits the log holds since `from`.
fn read_backs_since(g: &Gl, from: usize) -> (usize, usize) {
    let log = &g.dev.log()[from..];
    let reads = log
        .iter()
        .map(|c| match c {
            Call::Submit { commands, .. } => commands.iter().filter(|c| matches!(c, Command::BufferRead { .. })).count(),
            _ => 0,
        })
        .sum();
    (reads, log.iter().filter(|c| matches!(c, Call::Wait { .. })).count())
}

#[test]
fn fixed_buffer_is_read_back_once() {
    // Ruling F8b: GL_FIXED data in the usual order, glBufferData then
    // glVertexAttribPointer(GL_FIXED), has no driver copy; the first draw
    // reads the store back, waiting for it, and keeps the copy, which
    // later sub-data updates, so no later draw reads back.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let fixed = |v: f32| ((v * 65536.0) as i32).to_le_bytes();
    let stored: Vec<u8> = [1.0f32, 2.0, 3.0].iter().flat_map(|&v| fixed(v)).collect();
    let name = array_buffer(&mut g, &stored);
    pointer(&mut g, 0, 1, GL_FIXED, 0, 0);
    enable(&mut g, 0, true);
    let exec = with_context(&mut g, |c, _| c.gl.buffer(name).exec()).unwrap().unwrap();
    assert!(with_context(&mut g, |c, _| c.gl.buffer(name).contents().is_none()).unwrap());
    let from = g.dev.log().len();
    let reads = g.dev.reads().len();
    prepare(&mut g, 0, 3).unwrap();
    // The read back is its own submission, waited for before staging.
    assert!(matches!(
        &g.dev.log()[from..from + 2],
        [Call::Submit { commands, .. }, Call::Wait { timeout_ns: -1, .. }]
            if commands == &[Command::BufferRead { buffer: exec, offset: 0, size: 12, dst: 0 }]
    ));
    assert_eq!(read_backs_since(&g, from), (1, 1));
    flush(&mut g);
    assert_eq!(g.dev.reads()[reads..], [floats(&[1.0, 2.0, 3.0])]);
    let from = g.dev.log().len();
    unsafe { buffer_sub_data(&mut g, GL_ARRAY_BUFFER, 4, 4, fixed(-5.0).as_ptr().cast()) };
    prepare(&mut g, 0, 3).unwrap();
    prepare(&mut g, 1, 1).unwrap();
    flush(&mut g);
    assert_eq!(read_backs_since(&g, from), (0, 0));
    let n = g.dev.reads().len();
    assert_eq!(g.dev.reads()[n - 2..], [floats(&[1.0, -5.0, 3.0]), floats(&[-5.0])]);
    assert!(diags().is_empty());
}

#[test]
fn repacked_layout_is_read_back_once() {
    // A layout WebGL 2 refuses is repacked from a copy read back once.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let bytes: Vec<u8> = (0..40u8).collect();
    array_buffer(&mut g, &bytes);
    pointer(&mut g, 0, 2, GL_SHORT, 0, 1);
    enable(&mut g, 0, true);
    let from = g.dev.log().len();
    prepare(&mut g, 0, 2).unwrap();
    prepare(&mut g, 0, 3).unwrap();
    assert_eq!(read_backs_since(&g, from), (1, 1));
    flush(&mut g);
    let n = g.dev.reads().len();
    assert_eq!(g.dev.reads()[n - 2..], [(1..9).collect::<Vec<u8>>(), (1..13).collect::<Vec<u8>>()]);
    assert!(diags().is_empty());
}

#[test]
fn staging_checks_the_executor_buffer_limit_first() {
    // A location with no staging buffer needs an executor name: with the
    // context at its limit the draw is GL_OUT_OF_MEMORY before any copy
    // is made or anything encoded.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let client = [0f32; 8];
    pointer(&mut g, 0, 4, GL_FLOAT, 0, client.as_ptr() as usize);
    enable(&mut g, 0, true);
    with_context(&mut g, |c, _| c.gl.exec_buffers_mut().set_live(buf::MAX_BUFFERS)).unwrap();
    let from = g.dev.log().len();
    // Two failing allocations: a staging copy's and its one retry.
    format::fail_staging(2);
    assert_eq!(prepare(&mut g, 0, 2), Err(GL_OUT_OF_MEMORY));
    // The staging copy was never tried: the failures armed above are
    // still pending and fail the next copy.
    with_context(&mut g, |c, _| c.gl.exec_buffers_mut().set_live(0)).unwrap();
    assert_eq!(prepare(&mut g, 0, 2), Err(GL_OUT_OF_MEMORY));
    assert_eq!(sent_since(&mut g, from), []);
    prepare(&mut g, 0, 2).unwrap();
}

// --- Draws (slice 4b Task 5). ---------------------------------------------

use super::draw::{draw_arrays, draw_elements};
use kgpu_stream::{DrawState, draw as kdraw};

/// The draw-time records in `commands`: everything but the vertex arrays'
/// staging and state, which the tests above pin.
fn draw_records(commands: &[Command]) -> Vec<Command> {
    commands
        .iter()
        .filter(|c| {
            matches!(c, Command::DrawState(_) | Command::TextureBind { .. } | Command::Draw { .. } | Command::DrawIndexed { .. })
        })
        .copied()
        .collect()
}

pub(super) fn element_buffer(g: &mut Gl, bytes: &[u8]) -> GLuint {
    let mut name = 0;
    unsafe { gen_buffers(g, 1, &mut name) };
    state(g, |s| s.bind_buffer(GL_ELEMENT_ARRAY_BUFFER, name)).unwrap();
    unsafe { buffer_data(g, GL_ELEMENT_ARRAY_BUFFER, bytes.len() as GLsizeiptr, bytes.as_ptr().cast(), GL_STATIC_DRAW) };
    flush(g);
    name
}

/// A program at the triangle's three vertices, from a 48-byte FLOAT buffer.
pub(super) fn triangle(g: &mut Gl) -> GLuint {
    program(g);
    let buffer = array_buffer(g, &floats(&[0.0; 12]));
    pointer(g, 0, 4, GL_FLOAT, 0, 0);
    enable(g, 0, true);
    buffer
}

#[test]
fn draw_validation_errors() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    let from = g.dev.log().len();
    // §2.8: an unknown mode, then a negative count or first.
    draw_arrays(&mut g, 7, 0, 3);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, -1);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, -1, 3);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    unsafe { draw_elements(&mut g, 7, 3, GL_UNSIGNED_SHORT, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    // GL_UNSIGNED_INT needs GL_OES_element_index_uint, not exposed.
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, 0x1405, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, -1, GL_UNSIGNED_SHORT, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // §4.4.5: an incomplete framebuffer object.
    let mut fbo = 0;
    unsafe { gen_framebuffers(&mut g, 1, &mut fbo) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_INVALID_FRAMEBUFFER_OPERATION);
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0)).unwrap();
    // A zero count draws nothing, with no error.
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // §2.10.3: with no program in use, the results are undefined and it is
    // not an error: nothing is drawn.
    use_program(&mut g, 0);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(draw_records(&sent_since(&mut g, from)).is_empty());
    assert!(diags().is_empty());
}

#[test]
fn incomplete_primitives_send_no_draw() {
    // §2.6.1: too few vertices for one primitive draw nothing, with no
    // error, and nothing is sent; one primitive's worth is sent.
    // [RUNTIME-WORKAROUND: FIREFOX-SHORT-UBYTE-DRAW-RESTART] The indexed
    // half pins what keeps such a draw away from Firefox.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    element_buffer(&mut g, &[0u8, 1, 2]);
    let from = g.dev.log().len();
    // GL_LINES, GL_LINE_LOOP, GL_LINE_STRIP, GL_TRIANGLES, GL_TRIANGLE_STRIP
    // and GL_TRIANGLE_FAN short of one primitive.
    for (mode, count) in [(1, 1), (2, 1), (3, 1), (4, 2), (5, 1), (6, 2)] {
        draw_arrays(&mut g, mode, 0, count);
        unsafe { draw_elements(&mut g, mode, count, GL_UNSIGNED_BYTE, core::ptr::null()) };
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "mode {mode}");
    }
    assert!(draw_records(&sent_since(&mut g, from)).iter().all(|c| !matches!(c, Command::Draw { .. } | Command::DrawIndexed { .. })));
    let from = g.dev.log().len();
    for (mode, count) in [(0, 1), (2, 2), (5, 3)] {
        draw_arrays(&mut g, mode, 0, count);
        unsafe { draw_elements(&mut g, mode, count, GL_UNSIGNED_BYTE, core::ptr::null()) };
    }
    let sent = draw_records(&sent_since(&mut g, from));
    assert_eq!(sent.iter().filter(|c| matches!(c, Command::Draw { .. } | Command::DrawIndexed { .. })).count(), 6);
    assert!(diags().is_empty());
}

/// GL_TRIANGLES (§2.6.1).
pub(super) const GL_TRIANGLES_MODE: GLenum = 4;

#[test]
fn a_triangle_draw_sends_program_state_and_record() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let buffer = triangle(&mut g);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let exec = with_context(&mut g, |c, _| c.gl.buffer(buffer).exec().unwrap()).unwrap();
    // The program is in use, the array read in place, and the draw.
    assert!(matches!(sent[0], Command::ProgramUse { .. }), "{sent:?}");
    assert!(sent.contains(&attrib(0, exec, 4, vtx::FLOAT, 16, 0)), "{sent:?}");
    assert_eq!(sent.last(), Some(&Command::Draw { mode: 4, first: 0, count: 3 }));
}

#[test]
fn state_sent_only_when_changed() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    // The initial state is what a new executor context holds: no record.
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(draw_records(&sent_since(&mut g, from)), [Command::Draw { mode: 4, first: 0, count: 3 }]);
    // A change is one DrawState with every field, once.
    state(&mut g, |s| {
        s.enable(GL_BLEND, true);
        s.blend_func_separate(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA, GL_ONE, GL_ZERO);
        s.enable(GL_DEPTH_TEST, true);
        s.depth_func(GL_LEQUAL);
        s.line_width(5.0);
    })
    .unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let want = DrawState {
        flags: kdraw::FLAG_BLEND | kdraw::FLAG_DEPTH_TEST,
        blend_func: [GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA, GL_ONE, GL_ZERO],
        depth_func: GL_LEQUAL,
        // §3.4: clamped to the aliased range, 1 to 1.
        line_width: 1.0,
        ..DrawState::INITIAL
    };
    let draw = Command::Draw { mode: 4, first: 0, count: 3 };
    assert_eq!(draw_records(&sent_since(&mut g, from)), [Command::DrawState(want), draw, draw]);
    // A state set back and forth between draws sends nothing.
    state(&mut g, |s| s.depth_func(GL_ALWAYS)).unwrap();
    state(&mut g, |s| s.depth_func(GL_LEQUAL)).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(draw_records(&sent_since(&mut g, from)), [draw]);
}

/// The blend uniform uploads (ruling F12) in `commands`: each one's
/// values.
fn blend_uploads(commands: &[Command]) -> Vec<[f32; 4]> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::UniformData(u) if u.location == kgpu_stream::prog::MAX_UNIFORM_LOCATIONS - 2 => {
                assert_eq!((u.count, u.type_, u.src), (1, GL_FLOAT_VEC4, kgpu_stream::uni::INLINE), "{u:?}");
                Some([0, 1, 2, 3].map(|i| f32::from_bits(u.data[i])))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn constant_blend_conflicts_fold_the_source_factor_into_the_shader() {
    // Ruling F12. WebGL 1.0 §6.13 (kept by WebGL 2) refuses a source and
    // destination RGB factor of which one is of the constant-color family
    // and the other of the constant-alpha family. The source RGB factor is
    // then a constant, so the driver sends ONE for it and sets _gBlendSrc
    // to its value, which the fragment shader multiplies its clamped color
    // by. The alpha factors are sent as set: the rule is on the RGB pair
    // only.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    let draw = Command::Draw { mode: 4, first: 0, count: 3 };
    let color = [0.25, 0.5, 0.75, 0.125];
    let cases = [
        // (src RGB, dst RGB, the factor folded in)
        (GL_CONSTANT_COLOR, GL_CONSTANT_ALPHA, [0.25, 0.5, 0.75]),
        (GL_CONSTANT_COLOR, GL_ONE_MINUS_CONSTANT_ALPHA, [0.25, 0.5, 0.75]),
        (GL_ONE_MINUS_CONSTANT_COLOR, GL_CONSTANT_ALPHA, [0.75, 0.5, 0.25]),
        (GL_ONE_MINUS_CONSTANT_COLOR, GL_ONE_MINUS_CONSTANT_ALPHA, [0.75, 0.5, 0.25]),
        (GL_CONSTANT_ALPHA, GL_CONSTANT_COLOR, [0.125; 3]),
        (GL_CONSTANT_ALPHA, GL_ONE_MINUS_CONSTANT_COLOR, [0.125; 3]),
        (GL_ONE_MINUS_CONSTANT_ALPHA, GL_CONSTANT_COLOR, [0.875; 3]),
        (GL_ONE_MINUS_CONSTANT_ALPHA, GL_ONE_MINUS_CONSTANT_COLOR, [0.875; 3]),
    ];
    // The alpha pair mixes the families too, which WebGL allows.
    let alpha = [GL_CONSTANT_COLOR, GL_ONE_MINUS_CONSTANT_ALPHA];
    // The executable starts at identity, and a factor equal to the last
    // one uploaded is not sent again.
    let mut held = [1.0; 4];
    for (src, dst, [r, gr, b]) in cases {
        state(&mut g, |s| {
            s.enable(GL_BLEND, true);
            s.blend_func_separate(src, dst, alpha[0], alpha[1]);
            s.blend_color(color[0], color[1], color[2], color[3]);
        })
        .unwrap();
        let from = g.dev.log().len();
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        let sent = sent_since(&mut g, from);
        let want = [r, gr, b, 1.0];
        let uploads: &[[f32; 4]] = if want == held { &[] } else { &[want] };
        assert_eq!(blend_uploads(&sent), uploads, "{src:#x} {dst:#x}");
        held = want;
        let records = draw_records(&sent);
        let Some(Command::DrawState(d)) = records.first() else { panic!("{records:?}") };
        assert_eq!(d.blend_func, [GL_ONE, dst, alpha[0], alpha[1]], "{src:#x} {dst:#x}");
        assert_eq!(d.blend_color, color);
        assert_eq!(records.last(), Some(&draw));
        // An upload precedes the draw record.
        if let Some(upload) = sent.iter().position(|c| matches!(c, Command::UniformData(_))) {
            assert!(upload < sent.iter().position(|c| *c == draw).unwrap());
        }
        // The model answers the factors as set (§6.1).
        let v = [GL_BLEND_SRC_RGB, GL_BLEND_DST_RGB, GL_BLEND_SRC_ALPHA, GL_BLEND_DST_ALPHA].map(|p| ints(&mut g, p)[0]);
        assert_eq!(v.map(|x| x as GLenum), [src, dst, alpha[0], alpha[1]]);
    }
    assert!(diags().is_empty(), "{:?}", diags());
}

#[test]
fn min_and_max_blending_folds_no_factor() {
    // ES 3.0.6 §4.1.7: the MIN and MAX equations take no factors, so a
    // conflicting RGB pair folds nothing into the shader: the uniform
    // stays 1s, and WebGL is still sent GL_ONE for the source factor.
    let (mut g, _) = Gl::current_es3(4, 4);
    triangle(&mut g);
    for equation in [es3::GL_MIN, es3::GL_MAX] {
        state(&mut g, |s| {
            s.enable(GL_BLEND, true);
            s.blend_equation_separate(equation, GL_FUNC_ADD);
            s.blend_func_separate(GL_CONSTANT_COLOR, GL_CONSTANT_ALPHA, GL_ONE, GL_ZERO);
            s.blend_color(0.25, 0.5, 0.75, 0.125);
        })
        .unwrap();
        let from = g.dev.log().len();
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        let sent = sent_since(&mut g, from);
        assert!(blend_uploads(&sent).iter().all(|u| *u == [1.0; 4]), "{equation:#x}");
        let records = draw_records(&sent);
        let Some(Command::DrawState(d)) = records.first() else { panic!("{records:?}") };
        assert_eq!(d.blend_func, [GL_ONE, GL_CONSTANT_ALPHA, GL_ONE, GL_ZERO], "{equation:#x}");
    }
    // Back to an additive equation, the factor is folded again.
    state(&mut g, |s| s.blend_equation_separate(GL_FUNC_ADD, GL_FUNC_ADD)).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(blend_uploads(&sent_since(&mut g, from)), [[0.25, 0.5, 0.75, 1.0]]);
    assert!(diags().is_empty(), "{:?}", diags());
}

#[test]
fn blend_color_clamps_only_for_fixed_point_targets() {
    // GL_EXT_color_buffer_half_float §4.1.6 (half-float review I3): the
    // constant color is stored unclamped, and clamped to [0, 1] when a
    // draw blends into a fixed-point color buffer. A folded factor (F12)
    // follows the target: 2 into RGBA16F, 1 into RGBA4. Any other use of
    // it is clamped (Known gaps).
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    let mut fbo = 0;
    unsafe { framebuffer::gen_framebuffers(&mut g, 1, &mut fbo) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    let mut rbs = [0; 2];
    unsafe { framebuffer::gen_renderbuffers(&mut g, 2, rbs.as_mut_ptr()) };
    for (rb, format) in [(rbs[0], GL_RGBA16F_EXT), (rbs[1], GL_RGBA4)] {
        state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, rb)).unwrap();
        framebuffer::renderbuffer_storage(&mut g, GL_RENDERBUFFER, format, 4, 4);
    }
    state(&mut g, |s| {
        s.enable(GL_BLEND, true);
        s.blend_func_separate(GL_CONSTANT_COLOR, GL_CONSTANT_ALPHA, GL_ONE, GL_ZERO);
        s.blend_color(2.0, -0.5, 0.5, 3.0);
    })
    .unwrap();
    let mut draw_into = |rb| {
        framebuffer::framebuffer_renderbuffer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
        let from = g.dev.log().len();
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        let sent = sent_since(&mut g, from);
        let state = draw_records(&sent).iter().find_map(|c| match c {
            Command::DrawState(d) => Some(d.blend_color),
            _ => None,
        });
        (state, blend_uploads(&sent))
    };
    // The DrawState's constant color is clamped for both targets (the
    // executor accepts only [0, 1]; Task 4 review I1), so the second draw
    // sends none; the folded factor keeps 2 on the floating-point target.
    assert_eq!(draw_into(rbs[0]), (Some([1.0, 0.0, 0.5, 1.0]), vec![[2.0, -0.5, 0.5, 1.0]]));
    assert_eq!(draw_into(rbs[1]), (None, vec![[1.0, 0.0, 0.5, 1.0]]));
    assert_eq!(get(&mut g, GL_BLEND_COLOR).unwrap().floats().0[..4], [2.0, -0.5, 0.5, 3.0]);
}

#[test]
fn float_target_draw_state_passes_the_executor() {
    // Task 4 review I1: glBlendColor(2, ...) and a draw into an RGBA16F
    // target. The DrawState the driver sends must be one the real
    // executor runs: its pre-run check refuses a blend color outside
    // [0, 1] with EINVAL, which loses the context.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    let mut fbo = 0;
    unsafe { framebuffer::gen_framebuffers(&mut g, 1, &mut fbo) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    let mut rb = 0;
    unsafe { framebuffer::gen_renderbuffers(&mut g, 1, &mut rb) };
    state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, rb)).unwrap();
    framebuffer::renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA16F_EXT, 4, 4);
    framebuffer::framebuffer_renderbuffer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
    state(&mut g, |s| {
        s.enable(GL_BLEND, true);
        s.blend_func_separate(GL_CONSTANT_COLOR, GL_ONE, GL_ONE, GL_ZERO);
        s.blend_color(2.0, -0.5, 0.5, 3.0);
    })
    .unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let Some(Command::DrawState(d)) = draw_records(&sent).first().cloned() else { panic!("{sent:?}") };
    let mut exec = super::listing_tests::executor();
    assert_eq!(super::listing_tests::submit(&mut exec, 2, &Command::DrawState(d), &[]), Ok(()));
}

#[test]
fn blend_uniform_is_identity_on_other_draws_and_uploaded_only_on_change() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    let identity = [1.0; 4];
    // A new executable's first draw uploads identity, since WebGL starts
    // the uniform at zero.
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(blend_uploads(&sent_since(&mut g, from)), [identity]);
    // Unchanged: nothing more.
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(blend_uploads(&sent_since(&mut g, from)), Vec::<[f32; 4]>::new());
    // Constant factors WebGL takes, ordinary blending and a constant-alpha
    // mix in the alpha pair only stay at identity, sent as set.
    let ordinary = [
        [GL_CONSTANT_COLOR, GL_ONE_MINUS_CONSTANT_COLOR, GL_ONE, GL_ZERO],
        [GL_CONSTANT_ALPHA, GL_ONE_MINUS_CONSTANT_ALPHA, GL_CONSTANT_COLOR, GL_CONSTANT_ALPHA],
        [GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA, GL_ONE, GL_ONE],
    ];
    for f in ordinary {
        state(&mut g, |s| {
            s.enable(GL_BLEND, true);
            s.blend_func_separate(f[0], f[1], f[2], f[3]);
            s.blend_color(0.25, 0.5, 0.75, 0.125);
        })
        .unwrap();
        let from = g.dev.log().len();
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
        let sent = sent_since(&mut g, from);
        assert_eq!(blend_uploads(&sent), Vec::<[f32; 4]>::new(), "{f:?}");
        let Some(Command::DrawState(d)) = draw_records(&sent).first().copied() else { panic!("{sent:?}") };
        assert_eq!(d.blend_func, f);
    }
    // A conflict uploads its factor once, however many draws use it.
    state(&mut g, |s| s.blend_func_separate(GL_CONSTANT_COLOR, GL_CONSTANT_ALPHA, GL_ONE, GL_ZERO)).unwrap();
    let from = g.dev.log().len();
    for _ in 0..3 {
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    }
    assert_eq!(blend_uploads(&sent_since(&mut g, from)), [[0.25, 0.5, 0.75, 1.0]]);
    // A new blend color is a new factor.
    state(&mut g, |s| s.blend_color(0.5, 0.5, 0.5, 0.5)).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(blend_uploads(&sent_since(&mut g, from)), [[0.5, 0.5, 0.5, 1.0]]);
    // With blending off the factors are unused: identity, and still ONE
    // for the source factor, so WebGL is never given the pair.
    state(&mut g, |s| s.enable(GL_BLEND, false)).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert_eq!(blend_uploads(&sent), [identity]);
    let Some(Command::DrawState(d)) = draw_records(&sent).first().copied() else { panic!("{sent:?}") };
    assert_eq!(d.blend_func, [GL_ONE, GL_CONSTANT_ALPHA, GL_ONE, GL_ZERO]);
    // Back to an ordinary function with blending on: identity is held.
    state(&mut g, |s| {
        s.enable(GL_BLEND, true);
        s.blend_func_separate(GL_ONE, GL_ONE, GL_ONE, GL_ONE);
    })
    .unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(blend_uploads(&sent_since(&mut g, from)), Vec::<[f32; 4]>::new());
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty(), "{:?}", diags());
}

#[test]
fn blend_uniform_follows_the_executable_in_use() {
    // Like the depth uniform, the value is the WebGL program's: each
    // executable is brought to the draw's factor, to its own program.
    let mut g = Gl::current_pbuffer_config(2);
    let a = program_from(&mut g, POS_VS, FS);
    array_buffer(&mut g, &floats(&[0.0; 12]));
    pointer(&mut g, 0, 4, GL_FLOAT, 0, 0);
    enable(&mut g, 0, true);
    state(&mut g, |s| {
        s.enable(GL_BLEND, true);
        s.blend_func_separate(GL_ONE_MINUS_CONSTANT_ALPHA, GL_CONSTANT_COLOR, GL_ONE, GL_ZERO);
        s.blend_color(0.0, 0.0, 0.0, 0.25);
    })
    .unwrap();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    program_from(&mut g, "attribute vec4 a_pos; void main() { gl_Position = -a_pos; }", FS);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert_eq!(blend_uploads(&sent), [[0.75, 0.75, 0.75, 1.0]]);
    let program = sent.iter().find_map(|c| match c {
        Command::UniformData(u) if u.location == kgpu_stream::prog::MAX_UNIFORM_LOCATIONS - 2 => Some(u.program),
        _ => None,
    });
    let use_b = sent.iter().find_map(|c| match c {
        Command::ProgramUse { program } => Some(*program),
        _ => None,
    });
    assert_eq!(program, use_b);
    // a already holds the factor.
    use_program(&mut g, a);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(blend_uploads(&sent_since(&mut g, from)), Vec::<[f32; 4]>::new());
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

/// `GL_CONTEXT_ROBUST_ACCESS_EXT` is TRUE only because no out-of-range
/// read a program can ask for reaches WebGL, which would refuse it and so
/// fault the context (Task 4 review). Draws are checked here, a non-indexed
/// and an indexed one past the arrays and indices past the element
/// buffer's store; `readn_pixels_bounds_buf_size` and
/// `getn_uniform_bounds_buf_size` cover the bounded reads.
#[test]
fn robust_access_out_of_range_draws_never_reach_webgl() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    let from = g.dev.log().len();
    // Vertices 1..=3 of a three-vertex buffer: skipped, no GL error.
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 1, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // An array whose offset puts its last vertex past the store.
    pointer(&mut g, 0, 4, GL_FLOAT, 0, 4);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    pointer(&mut g, 0, 4, GL_FLOAT, 0, 0);
    // An index past the arrays: skipped.
    let indices: Vec<u8> = [0u16, 1, 3].iter().flat_map(|i| i.to_le_bytes()).collect();
    element_buffer(&mut g, &indices);
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // Indices past the element buffer's store, by count and by offset:
    // GL_INVALID_OPERATION from the driver, as WebGL would answer it.
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 4, GL_UNSIGNED_SHORT, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, 2usize as *const core::ffi::c_void) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(draw_records(&sent_since(&mut g, from)).iter().all(|c| !matches!(c, Command::Draw { .. } | Command::DrawIndexed { .. })));
    // An offset that is not a multiple of the index size, inside the
    // store: ES 2.0 §2.9's alignment rule is a requirement on the client,
    // whose violation is undefined, not an error. WebGL would refuse it in
    // place, so the driver stages the draw's indices and the executor
    // sees an aligned offset of the staging buffer (Task 5 review M7: no
    // refusal reaches WebGL). Indices in range (all zero), so the draw is
    // sent (Task 6 review I3: this case must be able to fail).
    element_buffer(&mut g, &[0u8; 8]);
    let from_unaligned = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, 1usize as *const core::ffi::c_void) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = draw_records(&sent_since(&mut g, from_unaligned));
    assert!(matches!(sent.last(), Some(Command::DrawIndexed { count: 3, type_: GL_UNSIGNED_SHORT, offset, .. }) if offset % 2 == 0),
        "{sent:?}");
    // The context is not lost: an in-range draw still reaches the GPU.
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert!(matches!(draw_records(&sent_since(&mut g, from)).last(), Some(Command::Draw { first: 0, count: 3, .. })));
    diags();
}

#[test]
fn out_of_range_indexed_draw_skipped_with_diag() {
    // Review focus 1: an index past the end of an array's buffer must not
    // reach the executor (WebGL refuses it); GLES leaves it undefined, so
    // the draw is skipped with no GL error and one diagnostic.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    let indices: Vec<u8> = [0u16, 1, 3].iter().flat_map(|i| i.to_le_bytes()).collect();
    element_buffer(&mut g, &indices);
    let from = g.dev.log().len();
    for _ in 0..2 {
        unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, core::ptr::null()) };
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
    }
    assert!(draw_records(&sent_since(&mut g, from)).is_empty());
    let d = diags();
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].contains("attribute 0 reads past the end of buffer"), "{d:?}");
    // In range, from the buffer at an aligned offset: read in place (as
    // points: two vertices make no triangle, so would send nothing).
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, 0, 2, GL_UNSIGNED_SHORT, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let records = draw_records(&sent_since(&mut g, from));
    assert!(matches!(records.last(), Some(Command::DrawIndexed { count: 2, type_: GL_UNSIGNED_SHORT, offset: 0, .. })));
}

#[test]
fn huge_count_over_small_buffer() {
    // Review focus 5: indices past the element buffer's store are
    // GL_INVALID_OPERATION, as WebGL requires; a client count no staging
    // buffer can hold is GL_OUT_OF_MEMORY. Neither reaches the executor.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    element_buffer(&mut g, &[0, 1, 2, 0]);
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, i32::MAX, GL_UNSIGNED_SHORT, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, 2 as *const _) };
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    state(&mut g, |s| s.bind_buffer(GL_ELEMENT_ARRAY_BUFFER, 0)).unwrap();
    let client = [0u8; 4];
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, i32::MAX, GL_UNSIGNED_SHORT, client.as_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_OUT_OF_MEMORY);
    assert!(draw_records(&sent_since(&mut g, from)).is_empty());
    // Client indices, and an offset WebGL refuses (odd for 16-bit), are
    // staged into the context's index staging buffer.
    let client: Vec<u8> = [2u16, 1, 0].iter().flat_map(|i| i.to_le_bytes()).collect();
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, client.as_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let Some(&Command::DrawIndexed { buffer, offset: 0, count: 3, .. }) = sent.last() else { panic!("{sent:?}") };
    assert!(sent.contains(&Command::BufferData { buffer, size: 6, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ELEMENT_ARRAY_BUFFER, src_offset: 0 }));
    let unaligned: Vec<u8> = [0u8].into_iter().chain([0u16, 1, 2].iter().flat_map(|i| i.to_le_bytes())).collect();
    element_buffer(&mut g, &unaligned);
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, 1 as *const _) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent.last(), Some(&Command::DrawIndexed { buffer: b, offset: 0, .. }) if b == buffer), "{sent:?}");
}

#[test]
fn incomplete_texture_samples_black() {
    // §3.8.2: a sampler of an incomplete texture returns (0, 0, 0, 1): the
    // executor binds its black texture for unit texture 0. A complete one
    // is bound by its executor name; only changes are sent.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let vs = "attribute vec4 a_pos; void main() { gl_Position = a_pos; }";
    let fs = "precision mediump float; uniform sampler2D s; void main() { gl_FragColor = texture2D(s, vec2(0.5)); }";
    let shader = |g: &mut Gl, kind, text: &str| {
        let s = create_shader(g, kind);
        let text = CString::new(text).unwrap();
        let ptr: *const c_char = text.as_ptr();
        unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
        compile_shader(g, s);
        s
    };
    let (v, f) = (shader(&mut g, GL_VERTEX_SHADER, vs), shader(&mut g, GL_FRAGMENT_SHADER, fs));
    let p = create_program(&mut g);
    attach_shader(&mut g, p, v);
    attach_shader(&mut g, p, f);
    link_program(&mut g, p);
    use_program(&mut g, p);
    let name = CString::new("s").unwrap();
    let s = unsafe { get_uniform_location(&mut g, p, name.as_ptr()) };
    uniform_i(&mut g, s, 1, [3, 0, 0, 0]);
    array_buffer(&mut g, &floats(&[0.0; 12]));
    pointer(&mut g, 0, 4, GL_FLOAT, 0, 0);
    enable(&mut g, 0, true);
    // A 2x2 texture with level 0 only and the default mipmapping filter:
    // incomplete (§3.7.10).
    let mut tex = 0;
    unsafe { gen_textures(&mut g, 1, &mut tex) };
    state(&mut g, |s| {
        s.active_texture(GL_TEXTURE0 + 3);
        s.bind_texture(GL_TEXTURE_2D, tex);
    })
    .unwrap();
    let pixels = [255u8; 16];
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 2, 2, 0, GL_RGBA, GL_UNSIGNED_BYTE, pixels.as_ptr()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let draw = Command::Draw { mode: 4, first: 0, count: 3 };
    let black = Command::TextureBind { unit: 3, target: GL_TEXTURE_2D, texture: 0 };
    assert_eq!(draw_records(&sent_since(&mut g, from)), [black, draw]);
    // A NEAREST filter makes it complete: its executor texture is bound.
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    let exec = with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_2D).exec().unwrap()).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let bound = Command::TextureBind { unit: 3, target: GL_TEXTURE_2D, texture: exec };
    assert_eq!(draw_records(&sent_since(&mut g, from)), [bound, draw, draw]);
    // Deleted, the unit samples the default texture, which has no image:
    // black, which the executor's unit already is once the texture it held
    // is destroyed, so nothing more is sent.
    unsafe { delete_textures(&mut g, 1, &tex) };
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert!(sent.contains(&Command::TextureDestroy { texture: exec }), "{sent:?}");
    assert_eq!(draw_records(&sent), [draw]);
}

/// A current program linked from `vs` and `fs`, with its attributes at
/// their default locations; flushed, as `program` does.
fn program_from(g: &mut Gl, vs: &str, fs: &str) -> GLuint {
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
    link_program(g, p);
    use_program(g, p);
    assert_eq!(get_error(g), GL_NO_ERROR);
    flush(g);
    p
}

const POS_VS: &str = "attribute vec4 a_pos; void main() { gl_Position = a_pos; }";

/// A program drawing from a 48-byte FLOAT buffer at location 0.
fn triangle_from(g: &mut Gl, vs: &str, fs: &str) {
    program_from(g, vs, fs);
    array_buffer(g, &floats(&[0.0; 12]));
    pointer(g, 0, 4, GL_FLOAT, 0, 0);
    enable(g, 0, true);
}

#[test]
fn sampler_type_conflict_at_draw_is_invalid_operation() {
    // §2.10.5: samplers of different types on one texture unit (both
    // default to unit 0) make the draw GL_INVALID_OPERATION.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let fs = "precision mediump float; uniform sampler2D a; uniform samplerCube b;\n\
              void main() { gl_FragColor = texture2D(a, vec2(0.5)) + textureCube(b, vec3(1.0)); }";
    let p = program_from(&mut g, POS_VS, fs);
    array_buffer(&mut g, &floats(&[0.0; 12]));
    pointer(&mut g, 0, 4, GL_FLOAT, 0, 0);
    enable(&mut g, 0, true);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert!(draw_records(&sent_since(&mut g, from)).is_empty());
    // On units of their own, the draw is made.
    let b = CString::new("b").unwrap();
    let b = unsafe { get_uniform_location(&mut g, p, b.as_ptr()) };
    uniform_i(&mut g, b, 1, [1, 0, 0, 0]);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(matches!(draw_records(&sent_since(&mut g, from)).last(), Some(Command::Draw { .. })));
}

/// A stencil state whose faces differ in reference, value mask and
/// writemask (and op), on a config with 8 stencil bits.
pub(super) fn differing_stencil_faces(g: &mut Gl) {
    state(g, |s| {
        s.enable(GL_STENCIL_TEST, true);
        s.stencil_func_separate(GL_FRONT, GL_EQUAL, 1, 0x0f);
        s.stencil_func_separate(GL_BACK, GL_GEQUAL, 2, 0xf0);
        s.stencil_mask_separate(GL_FRONT, 0x03);
        s.stencil_mask_separate(GL_BACK, 0x30);
        s.stencil_op_separate(GL_BACK, GL_KEEP, GL_KEEP, GL_INCR);
    })
    .unwrap();
}

/// Ruling F10's two passes of a polygon draw whose stencil faces differ
/// with culling off: back faces culled with the front face's reference
/// and masks, then front faces culled with the back face's.
fn two_passes(base: DrawState) -> [DrawState; 2] {
    let pass = |cull_face, stencil_ref, stencil_value_mask, stencil_writemask| DrawState {
        flags: base.flags | kdraw::FLAG_CULL_FACE,
        cull_face,
        stencil_ref,
        stencil_value_mask,
        stencil_writemask,
        ..base
    };
    [pass(GL_BACK, 1, 0x0f, 0x03), pass(GL_FRONT, 2, 0xf0, 0x30)]
}

#[test]
fn stencil_faces_drawn_in_two_passes_with_culling_off() {
    // WebGL 1.0 §6.10 takes one reference and pair of masks for both
    // faces. With culling off and faces that differ, F10 draws twice:
    // each pass reaches the stencil test with one face only (§3.5.1), so
    // each uses that face's state exactly (§4.1.4).
    let mut g = Gl::current_pbuffer_config(3);
    triangle(&mut g);
    differing_stencil_faces(&mut g);
    let base = DrawState {
        flags: kdraw::FLAG_STENCIL_TEST,
        stencil_ops: [
            [GL_EQUAL, GL_KEEP, GL_KEEP, GL_KEEP],
            [GL_GEQUAL, GL_KEEP, GL_KEEP, GL_INCR],
        ],
        ..DrawState::INITIAL
    };
    let [front, back] = two_passes(base);
    let draw = Command::Draw { mode: 4, first: 0, count: 3 };
    let from = g.dev.log().len();
    for _ in 0..2 {
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
    }
    // Each draw sends both passes: the second pass's state is what the
    // executor holds when the next draw starts.
    let records = draw_records(&sent_since(&mut g, from));
    let pair = [Command::DrawState(front), draw, Command::DrawState(back), draw];
    assert_eq!(records, [pair, pair].concat());
    // An indexed draw repeats the same indices in both passes.
    element_buffer(&mut g, &[0, 0, 1, 0, 2, 0]);
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let records = draw_records(&sent_since(&mut g, from));
    let indexed: Vec<Command> = records.iter().filter(|c| matches!(c, Command::DrawIndexed { .. })).copied().collect();
    assert_eq!(indexed.len(), 2, "{records:?}");
    assert_eq!(indexed[0], indexed[1]);
    assert_eq!(
        records.iter().filter(|c| matches!(c, Command::DrawState(_))).copied().collect::<Vec<_>>(),
        [Command::DrawState(front), Command::DrawState(back)]
    );
    // The front face's winding is sent as set: GL_BACK still names the
    // faces §2.12.1 calls back-facing under GL_CW.
    state(&mut g, |s| s.front_face(GL_CW)).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let cw = |d: DrawState| Command::DrawState(DrawState { front_face: GL_CW, ..d });
    assert_eq!(draw_records(&sent_since(&mut g, from)), [cw(front), draw, cw(back), draw]);
    // With the test off neither face's state is used: one pass, with the
    // front face's.
    state(&mut g, |s| {
        s.front_face(GL_CCW);
        s.enable(GL_STENCIL_TEST, false);
    })
    .unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let off = DrawState { flags: 0, stencil_ref: 1, stencil_value_mask: 0x0f, stencil_writemask: 0x03, ..base };
    assert_eq!(draw_records(&sent_since(&mut g, from)), [Command::DrawState(off), draw]);
    // No boundary is reported.
    assert!(diags().is_empty(), "{:?}", diags());
}

#[test]
fn two_stencil_passes_reorder_front_against_back_primitives() {
    // F10's documented approximation. GL processes a draw's primitives in
    // order (§2.6.1, §4.1.4), and two passes draw every front-facing
    // primitive before every back-facing one. Here triangle 0 is back
    // facing (clockwise) and triangle 1 front facing, and both cover the
    // same pixels. With the back face's op GL_INCR and the front face's
    // GL_REPLACE (reference 5) from stencil 0, GL gives 0 + 1 = 1, then 5:
    // 5. The two passes give 5, then 6: 6. The ops do not commute, so the
    // result differs. Where they commute (GL_INCR_WRAP against
    // GL_DECR_WRAP with depth writes off, as shadow volumes draw them;
    // with depth writes on, a later primitive's depth test depends on the
    // order) or the faces do not overlap, it is exact. This pins the order, front pass first, that makes the
    // result 6: the conformance record documents it.
    let mut g = Gl::current_pbuffer_config(3);
    program(&mut g);
    #[rustfmt::skip]
    let vertices = floats(&[
        // Clockwise: back facing under GL_CCW.
        -1.0, -1.0, 0.0, 1.0,   -1.0, 1.0, 0.0, 1.0,   1.0, -1.0, 0.0, 1.0,
        // Counter-clockwise: front facing.
        -1.0, -1.0, 0.0, 1.0,   1.0, -1.0, 0.0, 1.0,   -1.0, 1.0, 0.0, 1.0,
    ]);
    array_buffer(&mut g, &vertices);
    pointer(&mut g, 0, 4, GL_FLOAT, 0, 0);
    enable(&mut g, 0, true);
    state(&mut g, |s| {
        s.enable(GL_STENCIL_TEST, true);
        s.stencil_func_separate(GL_FRONT, GL_ALWAYS, 5, 0xff);
        s.stencil_func_separate(GL_BACK, GL_ALWAYS, 0, 0xff);
        s.stencil_op_separate(GL_FRONT, GL_KEEP, GL_KEEP, GL_REPLACE);
        s.stencil_op_separate(GL_BACK, GL_KEEP, GL_KEEP, GL_INCR);
    })
    .unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 6);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let records = draw_records(&sent_since(&mut g, from));
    let passes: Vec<(u32, i32)> = records
        .iter()
        .filter_map(|c| match c {
            Command::DrawState(d) => Some((d.cull_face, d.stencil_ref)),
            _ => None,
        })
        .collect();
    // Back faces culled first (the front pass, reference 5), then front
    // faces culled (the back pass, reference 0), each over all six
    // vertices.
    assert_eq!(passes, [(GL_BACK, 5), (GL_FRONT, 0)]);
    let draw = Command::Draw { mode: 4, first: 0, count: 6 };
    assert_eq!(records.iter().filter(|c| **c == draw).count(), 2, "{records:?}");
}

/// The depth uniform uploads (ruling F11) in `commands`: each one's
/// (near, far, diff, sign).
fn depth_uploads(commands: &[Command]) -> Vec<[f32; 4]> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::UniformData(u) if u.location == kgpu_stream::prog::MAX_UNIFORM_LOCATIONS - 1 => {
                assert_eq!((u.count, u.type_, u.src), (1, GL_FLOAT_VEC4, kgpu_stream::uni::INLINE), "{u:?}");
                Some([0, 1, 2, 3].map(|i| f32::from_bits(u.data[i])))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn reversed_depth_range_is_drawn_with_the_driver_depth_uniform() {
    // Ruling F11. WebGL 1.0 §6.12 refuses near past far, so the range is
    // sent ordered and the vertex shader negates gl_Position.z by
    // _gDepth.w = -1: window z is then GLES's (§2.12.1), with the depth
    // test on or off. _gDepth's other components are §7.5's gl_DepthRange
    // as set (near, far, far - near), not the ordered range.
    let mut g = Gl::current_pbuffer_config(2);
    triangle(&mut g);
    let draw = Command::Draw { mode: 4, first: 0, count: 3 };
    // A new executable's first draw uploads the uniform, which WebGL
    // starts at zero: the initial range, unflipped.
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(depth_uploads(&sent_since(&mut g, from)), [[0.0, 1.0, 1.0, 1.0]]);
    // Uploaded once: a draw with the range unchanged sends nothing.
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(depth_uploads(&sent_since(&mut g, from)), Vec::<[f32; 4]>::new());
    state(&mut g, |s| {
        s.enable(GL_DEPTH_TEST, true);
        s.depth_range(1.0, 0.25);
    })
    .unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert_eq!(depth_uploads(&sent), [[1.0, 0.25, -0.75, -1.0]]);
    let ordered = DrawState { flags: kdraw::FLAG_DEPTH_TEST, depth_range: [0.25, 1.0], ..DrawState::INITIAL };
    assert_eq!(draw_records(&sent), [Command::DrawState(ordered), draw]);
    // The upload precedes the draw record.
    let upload = sent.iter().position(|c| matches!(c, Command::UniformData(_))).unwrap();
    assert!(upload < sent.iter().position(|c| *c == draw).unwrap());
    // Back in order: unflipped again.
    state(&mut g, |s| s.depth_range(0.5, 0.75)).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(depth_uploads(&sent_since(&mut g, from)), [[0.5, 0.75, 0.25, 1.0]]);
    // Programs reading gl_DepthRange or gl_FragCoord draw too, and each
    // executable keeps its own value: a new one uploads at its first draw.
    state(&mut g, |s| s.depth_range(1.0, 0.0)).unwrap();
    let reads = [
        ("attribute vec4 a_pos; void main() { gl_Position = a_pos * gl_DepthRange.diff; }", FS),
        (POS_VS, "precision mediump float; void main() { gl_FragColor = vec4(gl_DepthRange.near); }"),
        (POS_VS, "precision mediump float; void main() { gl_FragColor = gl_FragCoord; }"),
    ];
    for (vs, fs) in reads {
        triangle_from(&mut g, vs, fs);
        let from = g.dev.log().len();
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "{vs} {fs}");
        let sent = sent_since(&mut g, from);
        assert_eq!(depth_uploads(&sent), [[1.0, 0.0, -1.0, -1.0]], "{vs} {fs}");
        assert_eq!(draw_records(&sent).last(), Some(&draw));
    }
    assert!(diags().is_empty(), "{:?}", diags());
}

#[test]
fn depth_uniform_follows_the_executable_in_use() {
    // The value is the WebGL program's (per executable): switching back
    // to a program that holds the current range uploads nothing, and one
    // that holds an older range is brought up to date.
    let mut g = Gl::current_pbuffer_config(2);
    let a = program_from(&mut g, POS_VS, FS);
    array_buffer(&mut g, &floats(&[0.0; 12]));
    pointer(&mut g, 0, 4, GL_FLOAT, 0, 0);
    enable(&mut g, 0, true);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let b = program_from(&mut g, "attribute vec4 a_pos; void main() { gl_Position = -a_pos; }", FS);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(depth_uploads(&sent_since(&mut g, from)), [[0.0, 1.0, 1.0, 1.0]]);
    use_program(&mut g, a);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(depth_uploads(&sent_since(&mut g, from)), Vec::<[f32; 4]>::new());
    state(&mut g, |s| s.depth_range(0.75, 0.25)).unwrap();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    flush(&mut g);
    use_program(&mut g, b);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert_eq!(depth_uploads(&sent), [[0.75, 0.25, -0.5, -1.0]]);
    // To b's executor program.
    let program = sent.iter().find_map(|c| match c {
        Command::UniformData(u) => Some(u.program),
        _ => None,
    });
    let use_b = sent.iter().find_map(|c| match c {
        Command::ProgramUse { program } => Some(*program),
        _ => None,
    });
    assert_eq!(program, use_b);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn feedback_loop_draw_skipped_with_one_diagnostic() {
    // §4.4.3: a texture sampled while it is the color image drawn to is
    // undefined in GLES and refused by WebGL: skipped, no GL error, one
    // diagnostic per context.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let fs = "precision mediump float; uniform sampler2D s; void main() { gl_FragColor = texture2D(s, vec2(0.5)); }";
    triangle_from(&mut g, POS_VS, fs);
    let mut tex = 0;
    unsafe { gen_textures(&mut g, 1, &mut tex) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, tex)).unwrap();
    unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 4, 4, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    tex_parameter_i(&mut g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    let mut fbo = 0;
    unsafe { gen_framebuffers(&mut g, 1, &mut fbo) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    super::framebuffer::framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let from = g.dev.log().len();
    for _ in 0..2 {
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
    }
    let sent = sent_since(&mut g, from);
    assert!(!sent.iter().any(|c| matches!(c, Command::Draw { .. })), "{sent:?}");
    let d = diags();
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].contains("a feedback loop"), "{d:?}");
}

#[test]
fn npot_textures_on_the_draw_path() {
    // GL_OES_texture_npot on the draw path (Tasks 6b-8 review M1): a
    // mipmapped NPOT texture with the initial REPEAT wraps is complete,
    // so a draw binds its executor texture, not the black one ES 2.0
    // alone required; and as a complete texture it is now seen as the
    // color image of a feedback loop, which skips the draw.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let fs = "precision mediump float; uniform sampler2D s; void main() { gl_FragColor = texture2D(s, vec2(0.5)); }";
    triangle_from(&mut g, POS_VS, fs);
    let mut tex = 0;
    unsafe { gen_textures(&mut g, 1, &mut tex) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, tex)).unwrap();
    let (mut w, mut h, mut level) = (6, 3, 0);
    loop {
        unsafe { tex_image_2d(&mut g, GL_TEXTURE_2D, level, GL_RGBA as GLint, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
        assert_eq!(get_error(&mut g), GL_NO_ERROR, "level {level}");
        if (w, h) == (1, 1) { break; }
        (w, h, level) = ((w / 2).max(1), (h / 2).max(1), level + 1);
    }
    let exec = with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_2D).exec().unwrap()).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(sent.contains(&Command::TextureBind { unit: 0, target: GL_TEXTURE_2D, texture: exec }), "{sent:?}");
    assert!(sent.iter().any(|c| matches!(c, Command::Draw { .. })), "{sent:?}");

    let mut fbo = 0;
    unsafe { gen_framebuffers(&mut g, 1, &mut fbo) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    super::framebuffer::framebuffer_texture_2d(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(!sent.iter().any(|c| matches!(c, Command::Draw { .. })), "{sent:?}");
    assert!(diags().iter().any(|d| d.contains("a feedback loop")), "{:?}", diags());
}

#[test]
fn client_arrays_are_not_range_checked_against_buffers() {
    // Review focus 1 checks buffer arrays only: a client array is the
    // application's promise (§2.8). An indexed draw over a client array
    // stages the indices' range [lo, hi] and draws.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let client: Vec<f32> = (0..24).map(|i| i as f32).collect();
    pointer(&mut g, 0, 4, GL_FLOAT, 0, client.as_ptr() as usize);
    enable(&mut g, 0, true);
    let indices: Vec<u8> = [5u16, 3, 4].iter().flat_map(|i| i.to_le_bytes()).collect();
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, indices.as_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent.last(), Some(Command::DrawIndexed { count: 3, offset: 0, .. })), "{sent:?}");
    // Vertices 3..=5 are staged at their own vertex numbers: 48 bytes at
    // byte 48 of location 0's staging buffer.
    assert!(
        sent.iter().any(|c| matches!(c, Command::BufferSubData { offset: 48, size: 48, .. })),
        "{sent:?}"
    );
    assert!(diags().is_empty());
}

#[test]
fn a_deleted_array_buffer_leaves_no_dangling_attribute() {
    // §2.9: deleting a buffer reverts every attribute binding to it to 0
    // (there are no share groups, so no other context holds the name), so
    // no later draw looks up a dangling buffer name.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let buffer = triangle(&mut g);
    unsafe { super::buffer::delete_buffers(&mut g, 1, &buffer) };
    assert_eq!(with_context(&mut g, |c, _| c.gl.attrib(0).buffer).unwrap(), 0);
    // Disabled, the array is not read; the draw must not look the name up.
    enable(&mut g, 0, false);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn index_staging_failure_queues_nothing_of_the_draw() {
    // Indices WebGL cannot read in place (an offset that is not a multiple
    // of the index size) are copied, only the draw's own bytes, before the
    // program, uniforms or arrays are queued: a failed copy is
    // GL_OUT_OF_MEMORY with nothing of the draw sent.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    let unaligned: Vec<u8> = [0u8].into_iter().chain([0u16, 1, 2].iter().flat_map(|i| i.to_le_bytes())).collect();
    element_buffer(&mut g, &unaligned);
    let from = g.dev.log().len();
    format::fail_staging(2);
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, 1 as *const _) };
    assert_eq!(get_error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(sent_since(&mut g, from), []);
    // Then the copy is the draw's 6 bytes, not the buffer's store.
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, 1 as *const _) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let Some(&Command::DrawIndexed { buffer, offset: 0, .. }) = sent.last() else { panic!("{sent:?}") };
    let upload = |c: &Command| matches!(c, Command::BufferSubData { buffer: b, offset: 0, size: 6, .. } if *b == buffer);
    assert!(sent.iter().any(upload), "{sent:?}");
}

#[test]
fn non_finite_polygon_offsets_are_sent_finite() {
    // The executor refuses non-finite offsets (WebGL's state key could not
    // tell them apart); the driver sends them finite and queries answer
    // the value set.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    triangle(&mut g);
    state(&mut g, |s| s.polygon_offset(f32::NAN, f32::NEG_INFINITY)).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let want = DrawState { polygon_offset: [0.0, f32::MIN], ..DrawState::INITIAL };
    assert_eq!(draw_records(&sent_since(&mut g, from))[0], Command::DrawState(want));
}

#[test]
fn restart_valued_indices_are_widened() {
    // WebGL 2 always restarts a primitive at the index type's largest
    // value (WebGL 2.0 §5.18); GLES 2.0 draws that index as a vertex. A
    // draw that uses it gets its indices widened to the next type, whose
    // largest value never occurs; other draws keep theirs.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let client = vec![0f32; 65536 * 4];
    pointer(&mut g, 0, 4, GL_FLOAT, 0, client.as_ptr() as usize);
    enable(&mut g, 0, true);
    for (type_, indices, wide_type, wide) in [
        (GL_UNSIGNED_BYTE, vec![0u8, 255, 7], GL_UNSIGNED_SHORT, [0u16, 255, 7].iter().flat_map(|i| i.to_le_bytes()).collect::<Vec<u8>>()),
        (
            GL_UNSIGNED_SHORT,
            [1u16, 65535, 2].iter().flat_map(|i| i.to_le_bytes()).collect(),
            kgpu_stream::draw::UNSIGNED_INT,
            [1u32, 65535, 2].iter().flat_map(|i| i.to_le_bytes()).collect(),
        ),
    ] {
        let from = g.dev.log().len();
        let reads = g.dev.reads().len();
        unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, type_, indices.as_ptr().cast()) };
        assert_eq!(get_error(&mut g), GL_NO_ERROR);
        let sent = sent_since(&mut g, from);
        let Some(&Command::DrawIndexed { buffer, type_: sent_type, offset: 0, count: 3, .. }) = sent.last() else {
            panic!("{sent:?}")
        };
        assert_eq!(sent_type, wide_type);
        let size = wide.len() as u32;
        assert!(
            sent.iter().any(|c| matches!(c, Command::BufferSubData { buffer: b, offset: 0, size: s, .. } if *b == buffer && *s == size)),
            "{sent:?}"
        );
        assert!(g.dev.reads()[reads..].contains(&wide));
    }
    // Below the largest value, indices are sent as they are.
    let from = g.dev.log().len();
    let small = [0u8, 254, 7];
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_BYTE, small.as_ptr().cast()) };
    let sent = sent_since(&mut g, from);
    assert!(matches!(sent.last(), Some(Command::DrawIndexed { type_: GL_UNSIGNED_BYTE, .. })), "{sent:?}");
}

#[test]
fn restart_valued_element_buffer_indices_are_widened() {
    // The aligned element-buffer path, which WebGL would otherwise read in
    // place: indices reaching the type's largest value are read from the
    // buffer's widened copy, the whole store at the next type's size, at
    // twice the draw's offset.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let client = vec![0f32; 65536 * 4];
    pointer(&mut g, 0, 4, GL_FLOAT, 0, client.as_ptr() as usize);
    enable(&mut g, 0, true);
    let shorts: Vec<u8> = [9u16, 3, 65535, 4].iter().flat_map(|i| i.to_le_bytes()).collect();
    let elements = element_buffer(&mut g, &shorts);
    let from = g.dev.log().len();
    let reads = g.dev.reads().len();
    // Three indices from byte 2: 3, 65535, 4.
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, 2 as *const core::ffi::c_void) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let in_place = with_context(&mut g, |c, _| c.gl.buffer(elements).exec().unwrap()).unwrap();
    let Some(&Command::DrawIndexed { buffer, type_, offset: 4, count: 3, .. }) = sent.last() else { panic!("{sent:?}") };
    assert_ne!(buffer, in_place, "widened indices are not read in place");
    assert_eq!(type_, kgpu_stream::draw::UNSIGNED_INT);
    assert!(sent.contains(&Command::BufferCreate { buffer }), "{sent:?}");
    let wide: Vec<u8> = [9u32, 3, 65535, 4].iter().flat_map(|i| i.to_le_bytes()).collect();
    assert!(g.dev.reads()[reads..].contains(&wide));
}

#[test]
fn widened_copy_is_reused_until_the_store_changes() {
    // Slice 4b Task 7: dEQP's shader performance cases draw a 256x256
    // grid, whose u16 indices reach 65535, many times between waits.
    // Restaging the widened indices at every draw held a copy per draw
    // until it retired and ran the heap out (GL_OUT_OF_MEMORY). The copy
    // is made once and uploaded again only after the store changes.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let client = vec![0f32; 65536 * 4];
    pointer(&mut g, 0, 4, GL_FLOAT, 0, client.as_ptr() as usize);
    enable(&mut g, 0, true);
    let shorts: Vec<u8> = [0u16, 1, 65535, 2].iter().flat_map(|i| i.to_le_bytes()).collect();
    let elements = element_buffer(&mut g, &shorts);
    let uploads = |sent: &[Command], exec: u32| {
        sent.iter().filter(|c| matches!(c, Command::BufferData { buffer, .. } if *buffer == exec)).count()
    };
    let draw = |g: &mut Gl, offset: usize| {
        unsafe { draw_elements(g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, offset as *const core::ffi::c_void) };
        assert_eq!(get_error(g), GL_NO_ERROR);
    };
    let from = g.dev.log().len();
    draw(&mut g, 0);
    let first = sent_since(&mut g, from);
    let Some(&Command::DrawIndexed { buffer: wide, offset: 0, .. }) = first.last() else { panic!("{first:?}") };
    assert_eq!(uploads(&first, wide), 1);
    // Later draws, at any aligned offset, read the same copy.
    let from = g.dev.log().len();
    draw(&mut g, 0);
    draw(&mut g, 2);
    let later = sent_since(&mut g, from);
    assert_eq!(uploads(&later, wide), 0, "{later:?}");
    assert!(!later.iter().any(|c| matches!(c, Command::BufferCreate { .. })), "{later:?}");
    let offsets: Vec<u32> = later
        .iter()
        .filter_map(|c| match c {
            Command::DrawIndexed { buffer, offset, .. } if *buffer == wide => Some(*offset),
            _ => None,
        })
        .collect();
    assert_eq!(offsets, [0, 4]);
    // glBufferSubData widens what it changes into the copy, which stays
    // fresh: the next draw uploads nothing of the store again. An
    // unaligned change takes every index it touches.
    let three = 3u16.to_le_bytes();
    let wide_patches = |sent: &[Command]| -> Vec<(u32, u32)> {
        sent.iter()
            .filter_map(|c| match c {
                Command::BufferSubData { buffer, offset, size, .. } if *buffer == wide => Some((*offset, *size)),
                _ => None,
            })
            .collect()
    };
    let reads = g.dev.reads().len();
    let from = g.dev.log().len();
    unsafe { buffer_sub_data(&mut g, GL_ELEMENT_ARRAY_BUFFER, 0, 2, three.as_ptr().cast()) };
    unsafe { buffer_sub_data(&mut g, GL_ELEMENT_ARRAY_BUFFER, 5, 2, [7u8, 9].as_ptr().cast()) };
    draw(&mut g, 0);
    let changed = sent_since(&mut g, from);
    assert_eq!(uploads(&changed, wide), 0, "{changed:?}");
    assert_eq!(wide_patches(&changed), [(0, 4), (8, 8)], "{changed:?}");
    let wide_bytes = |indices: &[u32]| -> Vec<u8> { indices.iter().flat_map(|i| i.to_le_bytes()).collect() };
    assert!(g.dev.reads()[reads..].contains(&wide_bytes(&[3])));
    // Bytes 5 and 6 are index 2's high byte and index 3's low byte.
    assert!(g.dev.reads()[reads..].contains(&wide_bytes(&[0x07ff, 9])));
    // glBufferData destroys the copy; the next draw that needs one makes
    // a new one.
    let from = g.dev.log().len();
    unsafe { buffer_data(&mut g, GL_ELEMENT_ARRAY_BUFFER, shorts.len() as GLsizeiptr, shorts.as_ptr().cast(), GL_STATIC_DRAW) };
    let respecified = sent_since(&mut g, from);
    assert!(respecified.contains(&Command::BufferDestroy { buffer: wide }), "{respecified:?}");
    let from = g.dev.log().len();
    draw(&mut g, 0);
    let sent = sent_since(&mut g, from);
    let Some(&Command::DrawIndexed { buffer: wide, offset: 0, .. }) = sent.last() else { panic!("{sent:?}") };
    assert!(sent.contains(&Command::BufferCreate { buffer: wide }), "{sent:?}");
    assert_eq!(uploads(&sent, wide), 1);
    // Deleting the buffer destroys both executor buffers.
    let own = with_context(&mut g, |c, _| c.gl.buffer(elements).exec().unwrap()).unwrap();
    let from = g.dev.log().len();
    unsafe { delete_buffers(&mut g, 1, &elements) };
    let sent = sent_since(&mut g, from);
    assert!(sent.contains(&Command::BufferDestroy { buffer: own }), "{sent:?}");
    assert!(sent.contains(&Command::BufferDestroy { buffer: wide }), "{sent:?}");
}

#[test]
fn widened_copy_staging_failure_stages_the_draw_instead() {
    // Slice 4b review: the copy widens the whole store, up to
    // buf::MAX_SIZE. Where the heap cannot hold that, the draw stages its
    // own indices widened, as it did before the copy existed, rather than
    // fail a draw whose own indices fit.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let client = vec![0f32; 65536 * 4];
    pointer(&mut g, 0, 4, GL_FLOAT, 0, client.as_ptr() as usize);
    enable(&mut g, 0, true);
    let shorts: Vec<u8> = [0u16, 1, 65535, 2].iter().flat_map(|i| i.to_le_bytes()).collect();
    let elements = element_buffer(&mut g, &shorts);
    // Both tries of the store's copy fail (the second after reclaiming).
    format::fail_staging(2);
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, core::ptr::null()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let Some(&Command::DrawIndexed { buffer, offset: 0, .. }) = sent.last() else { panic!("{sent:?}") };
    // The draw's own 3 indices at 4 bytes, not the store's 4.
    let own = |c: &Command| {
        matches!(c, Command::BufferData { buffer: b, size: 12, .. } | Command::BufferSubData { buffer: b, size: 12, .. } if *b == buffer)
    };
    assert!(sent.iter().any(own), "{sent:?}");
    assert!(!sent.iter().any(|c| matches!(c, Command::BufferData { size: 16, .. })), "{sent:?}");
    assert!(with_context(&mut g, |c, _| c.gl.buffer(elements).widened().is_none()).unwrap());
}

#[test]
fn widened_indices_past_the_buffer_limit_are_out_of_memory() {
    // Review focus 5: widening doubles the bytes. Client indices that fit
    // buf::MAX_SIZE as given but not widened are GL_OUT_OF_MEMORY before
    // anything of the draw is sent; the executor would refuse the store
    // and lose the context.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let client = vec![0f32; 256 * 4];
    pointer(&mut g, 0, 4, GL_FLOAT, 0, client.as_ptr() as usize);
    enable(&mut g, 0, true);
    let count = buf::MAX_SIZE as usize / 2 + 1;
    let mut indices = vec![0u8; count];
    indices[1] = 255;
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, count as GLsizei, GL_UNSIGNED_BYTE, indices.as_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_OUT_OF_MEMORY);
    let sent = sent_since(&mut g, from);
    assert!(draw_records(&sent).is_empty(), "{sent:?}");
    assert!(!sent.iter().any(|c| matches!(c, Command::BufferData { .. } | Command::ProgramUse { .. })), "{sent:?}");
    // The same count below the type's largest value is drawn unwidened.
    indices[1] = 254;
    unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, count as GLsizei, GL_UNSIGNED_BYTE, indices.as_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn stencil_faces_lowered_where_one_face_is_used() {
    // §4.1.4: points and lines use the front stencil state; §3.5.1: culled
    // polygons never reach the test. Where only one face's reference and
    // masks can be used, the draw is made with that face's.
    let mut g = Gl::current_pbuffer_config(3);
    triangle(&mut g);
    state(&mut g, |s| {
        s.enable(GL_STENCIL_TEST, true);
        s.stencil_func_separate(GL_FRONT, GL_EQUAL, 1, 0x0f);
        s.stencil_func_separate(GL_BACK, GL_EQUAL, 2, 0xf0);
    })
    .unwrap();
    let sent_ref = |g: &mut Gl, mode: GLenum| -> Option<(i32, u32)> {
        let from = g.dev.log().len();
        draw_arrays(g, mode, 0, 3);
        let error = get_error(g);
        let records = draw_records(&sent_since(g, from));
        let state = records.iter().rev().find_map(|c| match c {
            Command::DrawState(d) => Some((d.stencil_ref, d.stencil_value_mask)),
            _ => None,
        });
        (error == GL_NO_ERROR).then(|| state.unwrap_or_else(|| with_context(g, |c, _| c.gl.sent_draw_state_for_tests()).unwrap()))
    };
    // GL_LINES (1) and GL_POINTS (0): the front face's.
    assert_eq!(sent_ref(&mut g, 1), Some((1, 0x0f)));
    assert_eq!(sent_ref(&mut g, 0), Some((1, 0x0f)));
    // Triangles with both faces drawn: two passes (F10), the last with
    // the back face's.
    assert_eq!(sent_ref(&mut g, GL_TRIANGLES_MODE), Some((2, 0xf0)));
    // Back faces culled: the front's; front faces culled: the back's.
    state(&mut g, |s| s.enable(GL_CULL_FACE, true)).unwrap();
    assert_eq!(sent_ref(&mut g, GL_TRIANGLES_MODE), Some((1, 0x0f)));
    state(&mut g, |s| s.cull_face(GL_FRONT)).unwrap();
    assert_eq!(sent_ref(&mut g, GL_TRIANGLES_MODE), Some((2, 0xf0)));
    let _ = diags();
}

// --- Window y flip (slice 5 ruling G9): the driver's lowering ---

/// A 16x8 pbuffer standing in for a window surface of height 8: the
/// default framebuffer is then drawn y-flipped. EGL window surfaces set
/// this (slice 5 Task 9); the lowering is the same.
fn window() -> Gl {
    let (mut g, _) = Gl::current_pbuffer(16, 8);
    with_context(&mut g, |c, _| c.gl.set_window(Some(8))).unwrap();
    g
}

/// The flip uniform uploads (`uniform::FLIP_LOCATION`) in `commands`.
fn flip_uploads(commands: &[Command]) -> Vec<[f32; 4]> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::UniformData(u) if u.location == kgpu_stream::prog::MAX_UNIFORM_LOCATIONS - 3 => {
                Some([0, 1, 2, 3].map(|i| f32::from_bits(u.data[i])))
            }
            _ => None,
        })
        .collect()
}

fn last_draw_state(commands: &[Command]) -> DrawState {
    commands.iter().rev().find_map(|c| match c { Command::DrawState(d) => Some(*d), _ => None }).expect("a DrawState")
}

#[test]
fn flip_viewport_and_scissor_y() {
    // y' = H - (y + h) for the viewport and the scissor box.
    let mut g = window();
    triangle(&mut g);
    viewport(&mut g, 1, 1, 6, 3);
    state(&mut g, |s| { s.enable(GL_SCISSOR_TEST, true); s.scissor(2, 0, 5, 2) }).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert!(sent.contains(&Command::Viewport { x: 1, y: 4, w: 6, h: 3 }), "{sent:?}");
    let scissor = sent.iter().find_map(|c| match c { Command::SetState(b) => b.scissor_box, _ => None });
    assert_eq!(scissor, Some([2, 6, 5, 2]), "{sent:?}");
}

#[test]
fn flip_inverts_front_face() {
    // Negating y reverses winding: CCW goes as CW, CW as CCW, and the cull
    // face is unchanged.
    for (face, sent_face) in [(GL_CCW, kdraw::CW), (GL_CW, kdraw::CCW)] {
        let mut g = window();
        triangle(&mut g);
        state(&mut g, |s| { s.enable(GL_CULL_FACE, true); s.front_face(face) }).unwrap();
        let from = g.dev.log().len();
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
        let d = last_draw_state(&sent_since(&mut g, from));
        assert_eq!((d.front_face, d.cull_face), (sent_face, kdraw::BACK));
    }
}

#[test]
fn flip_polygon_offset_unchanged() {
    // §3.5.5's offset uses |dz/dx| and |dz/dy|: a y flip changes neither.
    let sent = |window_height: Option<i32>| {
        let (mut g, _) = Gl::current_pbuffer(16, 8);
        with_context(&mut g, |c, _| c.gl.set_window(window_height)).unwrap();
        triangle(&mut g);
        state(&mut g, |s| { s.enable(GL_POLYGON_OFFSET_FILL, true); s.polygon_offset(1.5, -2.0) }).unwrap();
        let from = g.dev.log().len();
        draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
        last_draw_state(&sent_since(&mut g, from)).polygon_offset
    };
    assert_eq!(sent(Some(8)), sent(None));
    assert_eq!(sent(Some(8)), [1.5, -2.0]);
}

#[test]
fn flip_uniform_sent_only_on_change() {
    let mut g = window();
    triangle(&mut g);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(flip_uploads(&sent_since(&mut g, from)), vec![[-1.0, 8.0, 0.0, 1.0]]);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(flip_uploads(&sent_since(&mut g, from)), Vec::<[f32; 4]>::new(), "unchanged: no upload");
    // Back to an unflipped target: one upload of the identity.
    with_context(&mut g, |c, _| c.gl.set_window(None)).unwrap();
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(flip_uploads(&sent_since(&mut g, from)), vec![[1.0, 0.0, 0.0, 1.0]]);
}

#[test]
fn fbo_and_pbuffer_never_flipped() {
    // A pbuffer: the identity flip, the viewport as set, CCW as CCW.
    let (mut g, _) = Gl::current_pbuffer(16, 8);
    triangle(&mut g);
    viewport(&mut g, 1, 1, 6, 3);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert!(sent.contains(&Command::Viewport { x: 1, y: 1, w: 6, h: 3 }), "{sent:?}");
    assert_eq!(flip_uploads(&sent), vec![[1.0, 0.0, 0.0, 1.0]]);
    // The initial draw state (CCW) needs no DrawState; none sends CW.
    assert!(sent.iter().all(|c| !matches!(c, Command::DrawState(d) if d.front_face == kdraw::CW)), "{sent:?}");
    // A framebuffer object while a window is current: unflipped too.
    let mut g = window();
    triangle(&mut g);
    let mut fbo = 0;
    unsafe { framebuffer::gen_framebuffers(&mut g, 1, &mut fbo) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    assert_eq!(state(&mut g, |s| s.flip_height()).unwrap(), None);
    // A draw into it (Task 7 review M6): the identity flip, the viewport
    // as set, and no CW front face, as for the pbuffer.
    let mut rb = 0;
    unsafe { framebuffer::gen_renderbuffers(&mut g, 1, &mut rb) };
    state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, rb)).unwrap();
    framebuffer::renderbuffer_storage(&mut g, GL_RENDERBUFFER, GL_RGBA4, 16, 8);
    framebuffer::framebuffer_renderbuffer(&mut g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    viewport(&mut g, 1, 1, 6, 3);
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    let sent = sent_since(&mut g, from);
    assert!(sent.iter().any(|c| matches!(c, Command::Draw { .. })), "{sent:?}");
    assert!(sent.contains(&Command::Viewport { x: 1, y: 1, w: 6, h: 3 }), "{sent:?}");
    assert!(flip_uploads(&sent).iter().all(|f| *f == [1.0, 0.0, 0.0, 1.0]), "{sent:?}");
    assert!(sent.iter().all(|c| !matches!(c, Command::DrawState(d) if d.front_face == kdraw::CW)), "{sent:?}");
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0)).unwrap();
    assert_eq!(state(&mut g, |s| s.flip_height()).unwrap(), Some(8));
}

#[test]
fn float_targets_draw_unclamped() {
    // GL_EXT_color_buffer_half_float §3.8.2 (Rust GPU slice 6, half-float
    // review C1): the fragment color is clamped to [0, 1] for a
    // fixed-point color buffer only. The wrapper clamps to _gFlip.zw, so
    // a draw into an RGBA16F renderbuffer sends the whole float range, and
    // the next draw into a fixed-point one sends [0, 1] again.
    let (mut g, _) = Gl::current_pbuffer(16, 8);
    triangle(&mut g);
    let mut fbo = 0;
    unsafe { framebuffer::gen_framebuffers(&mut g, 1, &mut fbo) };
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    let mut rbs = [0; 2];
    unsafe { framebuffer::gen_renderbuffers(&mut g, 2, rbs.as_mut_ptr()) };
    for (rb, format) in [(rbs[0], GL_RGBA16F_EXT), (rbs[1], GL_RGBA4)] {
        state(&mut g, |s| s.bind_renderbuffer(GL_RENDERBUFFER, rb)).unwrap();
        framebuffer::renderbuffer_storage(&mut g, GL_RENDERBUFFER, format, 16, 8);
    }
    let draw_into = |g: &mut Gl, rb| {
        framebuffer::framebuffer_renderbuffer(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, rb);
        assert_eq!(get_error(g), GL_NO_ERROR);
        let from = g.dev.log().len();
        draw_arrays(g, GL_TRIANGLES_MODE, 0, 3);
        flip_uploads(&sent_since(g, from))
    };
    assert_eq!(draw_into(&mut g, rbs[0]), vec![[1.0, 0.0, -f32::MAX, f32::MAX]]);
    assert_eq!(draw_into(&mut g, rbs[1]), vec![[1.0, 0.0, 0.0, 1.0]]);
}

#[test]
fn flip_read_pixels_rows() {
    // A 4x2 read of a window: the executor reads the rectangle at storage
    // y, top row first, and the driver returns GL's bottom row first.
    let mut g = window();
    g.dev.ramp_reads();
    let mut out = [0u8; 4 * 2 * 4];
    unsafe { read_pixels(&mut g, 0, 3, 4, 2, GL_RGBA, GL_UNSIGNED_BYTE, out.as_mut_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let reads: Vec<Command> = g.submits().iter().flat_map(|(c, _)| c.clone())
        .filter(|c| matches!(c, Command::ReadPixels { .. })).collect();
    assert!(matches!(reads.last(), Some(Command::ReadPixels { x: 0, y: 3, w: 4, h: 2, .. })), "{reads:?}");
    // Staging row 1 (ramp 4..8) is GL row 0; staging row 0 is GL row 1.
    let firsts: Vec<u8> = out.chunks_exact(4).map(|p| p[0]).collect();
    assert_eq!(firsts, [4, 5, 6, 7, 0, 1, 2, 3]);
}

#[test]
fn flip_copy_tex_image_rows() {
    // glCopyTexImage2D from a window (slice 5 Task 9, ruling G9): the
    // rectangle at storage y, H - (y + h), with COPY_FLIP_Y, which the
    // executor copies with its rows reversed (crates/gpu-executor
    // `flip_copy_tex_image_rows`).
    let mut g = window();
    let mut texture = 0;
    unsafe { texture::gen_textures(&mut g, 1, &mut texture) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, texture)).unwrap();
    texture::copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 1, 2, 4, 3, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let copies: Vec<Command> = g.submits().iter().flat_map(|(c, _)| c.clone())
        .filter(|c| matches!(c, Command::TextureCopy(_))).collect();
    assert!(matches!(copies.last(), Some(Command::TextureCopy(t)) if (t.x, t.y, t.width, t.height, t.flip_y) == (1, 3, 4, 3, true)),
        "{copies:?}");
    // From a framebuffer object: GL's y, unflipped.
    let (mut g, _) = Gl::current_pbuffer(16, 8);
    let mut texture = 0;
    unsafe { texture::gen_textures(&mut g, 1, &mut texture) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, texture)).unwrap();
    texture::copy_tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA, 1, 2, 4, 3, 0);
    flush(&mut g);
    let copies: Vec<Command> = g.submits().iter().flat_map(|(c, _)| c.clone())
        .filter(|c| matches!(c, Command::TextureCopy(_))).collect();
    assert!(matches!(copies.last(), Some(Command::TextureCopy(t)) if (t.y, t.flip_y) == (2, false)), "{copies:?}");
}

#[test]
fn flip_copy_tex_sub_image_rows() {
    // glCopyTexSubImage2D from a window: the clipped rectangle at storage
    // y with COPY_FLIP_Y; the destination offset stays GL's.
    let mut g = window();
    let mut texture = 0;
    unsafe { texture::gen_textures(&mut g, 1, &mut texture) };
    state(&mut g, |s| s.bind_texture(GL_TEXTURE_2D, texture)).unwrap();
    unsafe { texture::tex_image_2d(&mut g, GL_TEXTURE_2D, 0, GL_RGBA as GLint, 8, 8, 0, GL_RGBA, GL_UNSIGNED_BYTE, core::ptr::null()) };
    texture::copy_tex_sub_image_2d(&mut g, GL_TEXTURE_2D, 0, 1, 1, 0, 5, 2, 2);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let copies: Vec<Command> = g.submits().iter().flat_map(|(c, _)| c.clone())
        .filter(|c| matches!(c, Command::TextureCopySub(_))).collect();
    assert!(matches!(copies.last(), Some(Command::TextureCopySub(t))
        if (t.xoffset, t.yoffset, t.x, t.y, t.width, t.height, t.flip_y) == (1, 1, 0, 1, 2, 2, true)), "{copies:?}");
}

/// Slice 5 Task 9, ruling F19: a sampler program, client buffer A as a 2D
/// texture sibling on unit 0, and, when `output`, buffer B as the color
/// sibling of a bound framebuffer object; the BOs' handles.
fn sibling_scene(g: &mut Gl, output: bool) -> (u32, Option<u32>) {
    use super::image_tests::create;
    use super::texture::egl_image_target;
    const ARGB8888: u32 = 0x3432_5241;
    let fs = "precision mediump float; uniform sampler2D s; void main() { gl_FragColor = texture2D(s, vec2(0.5)); }";
    triangle_from(g, POS_VS, fs);
    let fd_a = g.dev.add_dmabuf(7, false, false);
    let image_a = create(g, fd_a, ARGB8888);
    let a = g.drv.image(image_a).unwrap().handle;
    let mut ta = 0;
    unsafe { gen_textures(g, 1, &mut ta) };
    state(g, |s| s.bind_texture(GL_TEXTURE_2D, ta)).unwrap();
    egl_image_target(g, GL_TEXTURE_2D, image_a, false);
    tex_parameter_i(g, GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST as GLint);
    let b = output.then(|| {
        let fd_b = g.dev.add_dmabuf(8, false, false);
        let image_b = create(g, fd_b, ARGB8888);
        let mut tb = 0;
        unsafe { gen_textures(g, 1, &mut tb) };
        state(g, |s| s.bind_texture(GL_TEXTURE_2D, tb)).unwrap();
        egl_image_target(g, GL_TEXTURE_2D, image_b, false);
        let mut fbo = 0;
        unsafe { gen_framebuffers(g, 1, &mut fbo) };
        state(g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
        super::framebuffer::framebuffer_texture_2d(g, GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tb, 0);
        state(g, |s| s.bind_texture(GL_TEXTURE_2D, ta)).unwrap();
        g.drv.image(image_b).unwrap().handle
    });
    assert_eq!(get_error(g), GL_NO_ERROR);
    flush(g);
    (a, b)
}

/// The BO entries of the last submission, sorted: (handle, access without
/// the BO bit).
fn listed_bos(g: &Gl) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = super::image_tests::listed(g).into_iter()
        .map(|(_, handle, access)| (handle, access & !wasm_posix_shared::kgpu::KGPU_ACCESS_BO)).collect();
    out.sort_unstable();
    out
}

#[test]
fn sampling_only_stream_lists_sibling_read() {
    // A draw into the pbuffer that samples sibling A lists A READ only.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (a, _) = sibling_scene(&mut g, false);
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    assert_eq!(listed_bos(&g), vec![(a, crate::kgpu::KGPU_ACCESS_READ)]);
}

#[test]
fn compositor_pattern_lists_client_read_and_output_write() {
    // A compositor samples client buffer A and renders into its own output
    // B: A READ, B WRITE, so A's implicit fence waits for no other reader.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (a, b) = sibling_scene(&mut g, true);
    let b = b.unwrap();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let mut want = vec![(a, crate::kgpu::KGPU_ACCESS_READ), (b, crate::kgpu::KGPU_ACCESS_WRITE)];
    want.sort_unstable();
    assert_eq!(listed_bos(&g), want);
}

#[test]
fn reading_a_sibling_framebuffer_binds_it_write() {
    // Task 8a review M2: a framebuffer object whose color is a sibling is
    // bound WRITE even when it is bound only to be read from, since the
    // executor refuses any bind of a BO-backed target without WRITE.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (_, b) = sibling_scene(&mut g, true);
    let b = b.unwrap();
    // Unbind, then bind it again only to read a pixel.
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, 0)).unwrap();
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    flush(&mut g);
    let fbo = 1;
    state(&mut g, |s| s.bind_framebuffer(GL_FRAMEBUFFER, fbo)).unwrap();
    let mut out = [0u8; 4];
    unsafe { read_pixels(&mut g, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, out.as_mut_ptr().cast()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let (_, buffers) = g.submits().pop().unwrap();
    let entry = buffers.iter().find(|e| e.access & wasm_posix_shared::kgpu::KGPU_ACCESS_BO != 0 && e.handle == b)
        .expect("the read lists B");
    assert_ne!(entry.access & crate::kgpu::KGPU_ACCESS_WRITE, 0);
}

#[test]
fn client_array_draws_share_one_staging_entry_per_submission() {
    // Slice review S1: each client-array glDrawElements stages its
    // vertices and its indices. With an entry per copy the 64-entry
    // buffer table filled every 32 draws, so 100 draws between two
    // glFinish calls made about 4 submissions, each past F15's count a
    // wait on the GPU while still issuing. The staging arena puts them in
    // one entry, so the whole frame is one submission.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    program(&mut g);
    let vertices = floats(&[0.0; 4 * 4]);
    let indices: [u16; 3] = [0, 1, 2];
    pointer(&mut g, 0, 4, GL_FLOAT, 0, vertices.as_ptr() as usize);
    enable(&mut g, 0, true);
    finish(&mut g);
    let from = g.dev.log().len();
    for _ in 0..100 {
        unsafe { draw_elements(&mut g, GL_TRIANGLES_MODE, 3, GL_UNSIGNED_SHORT, indices.as_ptr().cast()) };
    }
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    finish(&mut g);
    let submits: Vec<&Call> = g.dev.log()[from..].iter().filter(|c| matches!(c, Call::Submit { .. })).collect();
    assert_eq!(submits.len(), 1, "one submission for the frame");
    let Call::Submit { commands, buffers, .. } = submits[0] else { unreachable!() };
    assert_eq!(commands.iter().filter(|c| matches!(c, Command::DrawIndexed { .. })).count(), 100);
    assert_eq!(buffers.iter().filter(|b| b.access == crate::kgpu::KGPU_ACCESS_READ).count(), 1, "one staging entry");
    // Each draw's two copies are in it, at their own offsets.
    let uploads = commands.iter().filter(|c| matches!(c, Command::BufferSubData { .. })).count();
    assert_eq!(uploads, 200);
}

#[test]
fn external_texture_samples_as_a_2d_texture() {
    // GL_OES_EGL_image_external (slice 7 Task 1): a samplerExternalOES
    // reads the unit's external binding. WebGL 2 has no external target,
    // so the executor holds the texture as a 2D texture and binds it to the
    // unit's 2D target; the stream names the uniform a sampler2D.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let vs = "attribute vec4 a_pos; void main() { gl_Position = a_pos; }";
    let fs = "#extension GL_OES_EGL_image_external : require\n\
              precision mediump float; uniform samplerExternalOES s;\n\
              void main() { gl_FragColor = texture2D(s, vec2(0.5)) + texture2DProj(s, vec3(0.5)); }";
    let shader = |g: &mut Gl, kind, text: &str| {
        let s = create_shader(g, kind);
        let text = CString::new(text).unwrap();
        let ptr: *const c_char = text.as_ptr();
        unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
        compile_shader(g, s);
        s
    };
    let (v, f) = (shader(&mut g, GL_VERTEX_SHADER, vs), shader(&mut g, GL_FRAGMENT_SHADER, fs));
    let p = create_program(&mut g);
    attach_shader(&mut g, p, v);
    attach_shader(&mut g, p, f);
    link_program(&mut g, p);
    assert_eq!(get_program(&mut g, p, GL_LINK_STATUS), Some(1));
    // glGetActiveUniform reports the extension's type.
    let (mut size, mut ty, mut len) = (0, 0, 0);
    let mut name = [0 as c_char; 8];
    unsafe { get_active_uniform(&mut g, p, 0, 8, &mut len, &mut size, &mut ty, name.as_mut_ptr()) };
    assert_eq!((ty, size), (GL_SAMPLER_EXTERNAL_OES, 1));
    // The program the executor gets names it a sampler2D: its interface
    // table's type for the uniform is GL_SAMPLER_2D, which the stream
    // knows (`uni::TYPES`), never the extension's 0x8D66 (review M5).
    let reads = g.dev.reads().len();
    flush(&mut g);
    let created: Vec<_> = g
        .submits()
        .into_iter()
        .flat_map(|(c, _)| c)
        .filter_map(|c| match c {
            Command::ProgramCreate(pc) => Some(pc),
            _ => None,
        })
        .collect();
    let [create] = created[..] else { panic!("one ProgramCreate: {created:?}") };
    let uploaded = g.dev.reads()[reads..].to_vec();
    let table = &uploaded[create.interface as usize];
    let table = kgpu_stream::prog::Interface::parse(table, create.attributes, create.uniforms, 0, 0)
        .expect("a well-formed interface table");
    let types: Vec<(String, u32)> = table.uniforms().map(|(_, n, t)| (n.to_string(), t)).collect();
    let driver = [kandelo_glsl::FLIP_UNIFORM, kandelo_glsl::BLEND_UNIFORM, kandelo_glsl::DEPTH_UNIFORM];
    let samplers: Vec<u32> = types.iter().filter(|(n, _)| !driver.contains(&n.as_str())).map(|&(_, t)| t).collect();
    assert_eq!(samplers, [GL_SAMPLER_2D], "{types:?}");
    use_program(&mut g, p);
    let s = unsafe { get_uniform_location(&mut g, p, c"s".as_ptr()) };
    uniform_i(&mut g, s, 1, [2, 0, 0, 0]);
    array_buffer(&mut g, &floats(&[0.0; 12]));
    pointer(&mut g, 0, 4, GL_FLOAT, 0, 0);
    enable(&mut g, 0, true);
    // A dma-buf EGLImage sibling bound to unit 2's external target.
    let fd = g.dev.add_dmabuf(7, false, false);
    let image = super::image_tests::create(&mut g, fd, 0x3432_5241);
    let mut tex = 0;
    unsafe { gen_textures(&mut g, 1, &mut tex) };
    state(&mut g, |s| {
        s.active_texture(GL_TEXTURE0 + 2);
        s.bind_texture(GL_TEXTURE_EXTERNAL_OES, tex);
    })
    .unwrap();
    let from = g.dev.log().len();
    super::texture::egl_image_target(&mut g, GL_TEXTURE_EXTERNAL_OES, image, false);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let exec = with_context(&mut g, |c, _| c.gl.bound_texture(GL_TEXTURE_EXTERNAL_OES).exec().unwrap()).unwrap();
    let sent = sent_since(&mut g, from);
    // Created as a 2D texture, with the external parameters, then the BO's
    // sibling.
    assert_eq!(sent[0], Command::TextureCreate { texture: exec, target: GL_TEXTURE_2D });
    let params: Vec<_> = sent
        .iter()
        .filter_map(|c| match *c {
            Command::TextureParam { pname, value, .. } => Some((pname, value)),
            _ => None,
        })
        .collect();
    assert_eq!(params, [(GL_TEXTURE_MIN_FILTER, GL_LINEAR), (GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE), (GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE)]);
    assert!(sent.iter().any(|c| matches!(c, Command::TextureFromBo { .. })), "{sent:?}");
    let from = g.dev.log().len();
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    let bound = Command::TextureBind { unit: 2, target: GL_TEXTURE_2D, texture: exec };
    assert_eq!(draw_records(&sent), [bound, Command::Draw { mode: 4, first: 0, count: 3 }]);
    let uploads: Vec<GLenum> = sent
        .iter()
        .filter_map(|c| match c {
            Command::UniformData(u) if u.location == s as u32 => Some(u.type_),
            _ => None,
        })
        .collect();
    assert_eq!(uploads, [GL_SAMPLER_2D], "the stream's uniform type is sampler2D");
    // A sampler2D on the same unit is a conflict of two targets
    // (§2.10.5 with the extension's third).
    let fs2 = "#extension GL_OES_EGL_image_external : enable\n\
               precision mediump float; uniform samplerExternalOES s; uniform sampler2D t;\n\
               void main() { gl_FragColor = texture2D(s, vec2(0.5)) + texture2D(t, vec2(0.5)); }";
    let f2 = shader(&mut g, GL_FRAGMENT_SHADER, fs2);
    let p2 = create_program(&mut g);
    attach_shader(&mut g, p2, v);
    attach_shader(&mut g, p2, f2);
    link_program(&mut g, p2);
    use_program(&mut g, p2);
    for (uniform, unit) in [(c"s", 1), (c"t", 1)] {
        let at = unsafe { get_uniform_location(&mut g, p2, uniform.as_ptr()) };
        uniform_i(&mut g, at, 1, [unit, 0, 0, 0]);
    }
    draw_arrays(&mut g, GL_TRIANGLES_MODE, 0, 3);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    validate_program(&mut g, p2);
    assert_eq!(get_program(&mut g, p2, GL_VALIDATE_STATUS), Some(0));
}
