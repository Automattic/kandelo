//! Vertex arrays over `FakeDevice` (GLES 2.0.25 §2.7-2.8): what the
//! draw-time staging copies (F6, F7), and the vertex array records the
//! driver encodes, only when they change.

use super::draw::{index_range, max_index};
use super::tests::{Gl, diags};
use super::*;
use crate::kgpu::Call;
use core::ffi::c_char;
use kgpu_stream::{AttribPointer, buf, vtx};
use std::ffi::CString;
use std::vec::Vec;

const VS: &str = "attribute vec4 a_pos; attribute vec2 a_uv; attribute float a_w;\n\
                  void main() { gl_Position = a_pos + vec4(a_uv, a_w, 0.0); }";
const FS: &str = "precision mediump float; void main() { gl_FragColor = vec4(1.0); }";

/// A current program whose attributes `a_pos`, `a_uv` and `a_w` are at
/// locations 0, 1 and 2; location 3 and up are consumed by nothing.
fn program(g: &mut Gl) {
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
fn array_buffer(g: &mut Gl, bytes: &[u8]) -> GLuint {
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
    super::draw::prepare_arrays(g, "glDrawArrays", first, count).unwrap()
}

/// The commands submitted since `from` log entries, flushing first.
fn sent_since(g: &mut Gl, from: usize) -> Vec<Command> {
    flush(g);
    g.dev.log()[from..]
        .iter()
        .flat_map(|c| match c {
            Call::Submit { commands, .. } => commands.clone(),
            _ => Vec::new(),
        })
        .collect()
}

fn floats(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn attrib(index: u32, buffer: u32, size: i32, type_: u32, stride: i32, offset: u32) -> Command {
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
            Command::BufferData { buffer: staging, size: 48, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER },
            Command::BufferSubData { buffer: staging, offset: 0, size: 48, src: 0 },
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
    assert_eq!(sent_since(&mut g, from), [Command::BufferSubData { buffer: staging, offset: 32, size: 16, src: 0 }]);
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
            Command::BufferData { buffer: uv, size: 24, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER },
            Command::BufferSubData { buffer: uv, offset: 8, size: 16, src: 0 },
            attrib(1, uv, 2, vtx::FLOAT, 8, 0),
            Command::AttribEnable { index: 1, enabled: true },
            Command::BufferCreate { buffer: w },
            Command::BufferData { buffer: w, size: 12, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER },
            Command::BufferSubData { buffer: w, offset: 4, size: 8, src: 1 },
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
            Command::BufferData { buffer: big, size: 8, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER },
            Command::BufferSubData { buffer: big, offset: 0, size: 8, src: 0 },
            attrib(0, big, 4, vtx::UNSIGNED_BYTE, 4, 0),
            Command::AttribEnable { index: 0, enabled: true },
            Command::BufferCreate { buffer: odd },
            Command::BufferData { buffer: odd, size: 8, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER },
            Command::BufferSubData { buffer: odd, offset: 0, size: 8, src: 1 },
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
    assert_eq!(index_range(GL_UNSIGNED_SHORT, &bytes, 4), Some((2, 300)));
    assert_eq!(max_index(GL_UNSIGNED_SHORT, &bytes, 2), Some(7));
    assert_eq!(index_range(GL_UNSIGNED_BYTE, &[9, 4, 255], 3), Some((4, 255)));
    assert_eq!(max_index(GL_UNSIGNED_BYTE, &[9, 4, 255], 2), Some(9));
    // No index; fewer indices than the count; a type GLES 2.0 lacks.
    assert_eq!(index_range(GL_UNSIGNED_BYTE, &[1], 0), None);
    assert_eq!(index_range(GL_UNSIGNED_SHORT, &bytes, 5), None);
    assert_eq!(index_range(GL_UNSIGNED_SHORT, &bytes[..7], 4), None);
    assert_eq!(index_range(0x1405, &bytes, 1), None);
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
