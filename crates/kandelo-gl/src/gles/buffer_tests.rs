//! Buffer objects over `FakeDevice` (GLES 2.0.25 §2.9): the model's
//! errors and queries, the streams it encodes, and the upload bytes the
//! executor would read.

use super::tests::{Gl, diags, ints};
use super::*;
use crate::kgpu::{Call, KGPU_ACCESS_READ};
use core::ffi::c_void;
use kgpu_stream::buf;
use std::vec::Vec;

const NULL: *const c_void = core::ptr::null();

fn error(g: &mut Gl) -> GLenum {
    get_error(g)
}

fn gen_one(g: &mut Gl) -> GLuint {
    let mut name = 0;
    unsafe { gen_buffers(g, 1, &mut name) };
    assert_ne!(name, 0);
    name
}

fn bind(g: &mut Gl, target: GLenum, name: GLuint) {
    state(g, |s| s.bind_buffer(target, name)).unwrap();
}

fn data(g: &mut Gl, target: GLenum, size: GLsizeiptr, bytes: *const c_void, usage: GLenum) {
    unsafe { buffer_data(g, target, size, bytes, usage) }
}

fn sub(g: &mut Gl, target: GLenum, offset: GLintptr, size: GLsizeiptr, bytes: *const c_void) {
    unsafe { buffer_sub_data(g, target, offset, size, bytes) }
}

/// `glGetBufferParameteriv`, or `None` after an error.
fn param(g: &mut Gl, target: GLenum, pname: GLenum) -> Option<i32> {
    get_buffer_parameter(g, target, pname)
}

/// The commands of every context submission since `from` log entries.
fn commands_since(g: &Gl, from: usize) -> Vec<Command> {
    g.dev.log()[from..]
        .iter()
        .flat_map(|c| match c {
            Call::Submit { commands, .. } => commands.clone(),
            _ => Vec::new(),
        })
        .collect()
}

#[test]
fn buffer_lifecycle_and_queries() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let mut names = [0; 3];
    unsafe { gen_buffers(&mut g, 3, names.as_mut_ptr()) };
    let [a, b, c] = names;
    assert!(a != 0 && a != b && b != c && a != c);
    // A generated name is not a buffer until bound (§2.9, §6.1.4).
    assert_eq!(is_buffer(&mut g, a), GL_FALSE);
    assert_eq!(is_buffer(&mut g, 0), GL_FALSE);
    flush(&mut g);
    let from = g.dev.log().len();
    bind(&mut g, GL_ARRAY_BUFFER, a);
    bind(&mut g, GL_ELEMENT_ARRAY_BUFFER, b);
    assert_eq!((is_buffer(&mut g, a), is_buffer(&mut g, b), is_buffer(&mut g, c)), (GL_TRUE, GL_TRUE, GL_FALSE));
    assert_eq!((ints(&mut g, GL_ARRAY_BUFFER_BINDING), ints(&mut g, GL_ELEMENT_ARRAY_BUFFER_BINDING)), (vec![a as i32], vec![b as i32]));
    // A new buffer has a zero-size store and STATIC_DRAW (Table 6.3).
    for target in [GL_ARRAY_BUFFER, GL_ELEMENT_ARRAY_BUFFER] {
        assert_eq!(param(&mut g, target, GL_BUFFER_SIZE), Some(0));
        assert_eq!(param(&mut g, target, GL_BUFFER_USAGE), Some(GL_STATIC_DRAW as i32));
    }
    // A zero-size store on a buffer the executor does not hold changes
    // nothing it could read: nothing is encoded.
    data(&mut g, GL_ARRAY_BUFFER, 0, NULL, GL_DYNAMIC_DRAW);
    assert_eq!(param(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_USAGE), Some(GL_DYNAMIC_DRAW as i32));
    flush(&mut g);
    assert_eq!(commands_since(&g, from), []);
    // Each usage and size reads back; the executor's buffer is created
    // with the first store, named by the driver.
    for (size, usage) in [(10, GL_STREAM_DRAW), (3, GL_STATIC_DRAW), (0, GL_DYNAMIC_DRAW), (1024, GL_STREAM_DRAW)] {
        data(&mut g, GL_ARRAY_BUFFER, size, NULL, usage);
        assert_eq!(error(&mut g), GL_NO_ERROR);
        assert_eq!(param(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_SIZE), Some(size as i32));
        assert_eq!(param(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_USAGE), Some(usage as i32));
    }
    let bytes = [1u8, 2, 3, 4];
    data(&mut g, GL_ELEMENT_ARRAY_BUFFER, 4, bytes.as_ptr().cast(), GL_STATIC_DRAW);
    sub(&mut g, GL_ELEMENT_ARRAY_BUFFER, 1, 2, bytes.as_ptr().cast());
    let deleted = [a, 0, 999, b];
    unsafe { delete_buffers(&mut g, 4, deleted.as_ptr()) };
    assert_eq!(error(&mut g), GL_NO_ERROR, "0 and unused names are ignored");
    assert_eq!((is_buffer(&mut g, a), is_buffer(&mut g, b)), (GL_FALSE, GL_FALSE));
    flush(&mut g);
    let none = buf::NO_SOURCE;
    assert_eq!(
        commands_since(&g, from),
        [
            Command::BufferCreate { buffer: 1 },
            Command::BufferData { buffer: 1, size: 10, usage: GL_STREAM_DRAW, src: none, target: buf::ARRAY_BUFFER, src_offset: 0 },
            Command::BufferData { buffer: 1, size: 3, usage: GL_STATIC_DRAW, src: none, target: buf::ARRAY_BUFFER, src_offset: 0 },
            Command::BufferData { buffer: 1, size: 0, usage: GL_DYNAMIC_DRAW, src: none, target: buf::ARRAY_BUFFER, src_offset: 0 },
            Command::BufferData { buffer: 1, size: 1024, usage: GL_STREAM_DRAW, src: none, target: buf::ARRAY_BUFFER, src_offset: 0 },
            Command::BufferCreate { buffer: 2 },
            Command::BufferData { buffer: 2, size: 4, usage: GL_STATIC_DRAW, src: 0, target: buf::ELEMENT_ARRAY_BUFFER, src_offset: 0 },
            // Both uploads in the one staging arena entry (slice review S1).
            Command::BufferSubData { buffer: 2, offset: 1, size: 2, src: 0, src_offset: 4 },
            Command::BufferDestroy { buffer: 1 },
            Command::BufferDestroy { buffer: 2 },
        ]
    );
    assert_eq!(g.dev.reads()[g.dev.reads().len() - 2..], [vec![1, 2, 3, 4], vec![1, 2]]);
    // Deleted names are unused again; GenBuffers never returns a name in
    // use or one it reserved, and a reserved name can be deleted.
    let mut more = [0; 4];
    unsafe { gen_buffers(&mut g, 4, more.as_mut_ptr()) };
    assert!(!more.contains(&c) && !more.contains(&0));
    unsafe { delete_buffers(&mut g, 1, &c) };
    bind(&mut g, GL_ARRAY_BUFFER, a);
    assert_eq!((is_buffer(&mut g, a), param(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_SIZE)), (GL_TRUE, Some(0)));
    assert_eq!(error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn buffer_errors_per_section_2_9() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_ARRAY_BUFFER, name);
    data(&mut g, GL_ARRAY_BUFFER, 10, NULL, GL_STREAM_DRAW);
    flush(&mut g);
    let calls = g.dev.calls();
    let bytes = [0u8; 16];
    let p = bytes.as_ptr().cast::<c_void>();
    // dEQP's negative_api.buffer cases and §2.9's other errors, each
    // alone. Enums first, then values, then the binding.
    type Data = (&'static str, GLenum, GLsizeiptr, GLenum, GLenum);
    let data_cases: &[Data] = &[
        ("target", 0xFFFF_FFFF, 0, GL_STREAM_DRAW, GL_INVALID_ENUM),
        ("target TEXTURE_2D", GL_TEXTURE_2D, 1, GL_STREAM_DRAW, GL_INVALID_ENUM),
        ("usage", GL_ARRAY_BUFFER, 0, 0xFFFF_FFFF, GL_INVALID_ENUM),
        ("usage STREAM_READ (ES 3.0)", GL_ARRAY_BUFFER, 0, 0x88E1, GL_INVALID_ENUM),
        ("negative size", GL_ARRAY_BUFFER, -1, GL_STREAM_DRAW, GL_INVALID_VALUE),
        ("target before usage", 0, 0, 0, GL_INVALID_ENUM),
        ("usage before size", GL_ARRAY_BUFFER, -1, 0, GL_INVALID_ENUM),
    ];
    for &(what, target, size, usage, want) in data_cases {
        data(&mut g, target, size, p, usage);
        assert_eq!(error(&mut g), want, "BufferData: {what}");
    }
    type Sub = (&'static str, GLenum, GLintptr, GLsizeiptr, GLenum);
    let sub_cases: &[Sub] = &[
        ("target", 0xFFFF_FFFF, 1, 1, GL_INVALID_ENUM),
        ("negative offset", GL_ARRAY_BUFFER, -1, 1, GL_INVALID_VALUE),
        ("negative both", GL_ARRAY_BUFFER, -1, -1, GL_INVALID_VALUE),
        ("negative size", GL_ARRAY_BUFFER, 1, -1, GL_INVALID_VALUE),
        ("offset past the end", GL_ARRAY_BUFFER, 15, 1, GL_INVALID_VALUE),
        ("size past the end", GL_ARRAY_BUFFER, 1, 15, GL_INVALID_VALUE),
        ("offset + size past the end", GL_ARRAY_BUFFER, 8, 8, GL_INVALID_VALUE),
        ("one byte past the end", GL_ARRAY_BUFFER, 10, 1, GL_INVALID_VALUE),
    ];
    for &(what, target, offset, size, want) in sub_cases {
        sub(&mut g, target, offset, size, p);
        assert_eq!(error(&mut g), want, "BufferSubData: {what}");
    }
    // GLES leaves a NULL source undefined; the driver never reads through
    // one (a Kandelo choice, as glTexSubImage2D's).
    sub(&mut g, GL_ARRAY_BUFFER, 0, 1, NULL);
    assert_eq!(error(&mut g), GL_INVALID_VALUE, "NULL data");
    // An empty region at the end is valid and does nothing.
    sub(&mut g, GL_ARRAY_BUFFER, 10, 0, NULL);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    // Queries: target and pname are enums.
    assert_eq!(param(&mut g, 0, GL_BUFFER_SIZE), None);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    assert_eq!(param(&mut g, GL_ARRAY_BUFFER, GL_ARRAY_BUFFER_BINDING), None);
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    // Gen and Delete with a negative count.
    unsafe { gen_buffers(&mut g, -1, core::ptr::null_mut()) };
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    unsafe { delete_buffers(&mut g, -1, core::ptr::null()) };
    assert_eq!(error(&mut g), GL_INVALID_VALUE);
    // BindBuffer with a bad target.
    state(&mut g, |s| s.bind_buffer(0xFFFF_FFFF, 0)).unwrap();
    assert_eq!(error(&mut g), GL_INVALID_ENUM);
    // A refused call changed nothing and encoded nothing.
    assert_eq!(param(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_SIZE), Some(10));
    assert_eq!(param(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_USAGE), Some(GL_STREAM_DRAW as i32));
    flush(&mut g);
    assert_eq!(g.dev.calls(), calls, "refusals encode nothing");

    // With 0 bound: the reserved name has no store (INVALID_OPERATION),
    // after the enum and value checks.
    bind(&mut g, GL_ARRAY_BUFFER, 0);
    data(&mut g, GL_ARRAY_BUFFER, 0, NULL, GL_STREAM_DRAW);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION, "BufferData with 0 bound");
    sub(&mut g, GL_ARRAY_BUFFER, 1, 1, NULL);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION, "BufferSubData with 0 bound");
    assert_eq!(param(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_SIZE), None);
    assert_eq!(error(&mut g), GL_INVALID_OPERATION, "GetBufferParameteriv with 0 bound");
    data(&mut g, GL_ARRAY_BUFFER, -1, NULL, GL_STREAM_DRAW);
    assert_eq!(error(&mut g), GL_INVALID_VALUE, "a value error before the binding's");
    // The other target is independent of this one.
    bind(&mut g, GL_ELEMENT_ARRAY_BUFFER, name);
    assert_eq!(param(&mut g, GL_ELEMENT_ARRAY_BUFFER, GL_BUFFER_SIZE), Some(10));
    assert_eq!(error(&mut g), GL_NO_ERROR);
}

#[test]
fn a_store_the_executor_cannot_hold_is_out_of_memory() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_ARRAY_BUFFER, name);
    flush(&mut g);
    let calls = g.dev.calls();
    // Past buf::MAX_SIZE: §2.9's GL_OUT_OF_MEMORY, and the buffer keeps
    // its state.
    data(&mut g, GL_ARRAY_BUFFER, buf::MAX_SIZE as GLsizeiptr + 1, NULL, GL_STREAM_DRAW);
    assert_eq!(error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(param(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_SIZE), Some(0));
    // The executor's table is full.
    state(&mut g, |s| s.exec_buffers_mut().set_live(buf::MAX_BUFFERS)).unwrap();
    data(&mut g, GL_ARRAY_BUFFER, 4, NULL, GL_STREAM_DRAW);
    assert_eq!(error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(param(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_SIZE), Some(0));
    // A zero-size store needs no executor buffer.
    data(&mut g, GL_ARRAY_BUFFER, 0, NULL, GL_DYNAMIC_DRAW);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    assert_eq!(g.dev.calls(), calls);
    // The largest store fits.
    state(&mut g, |s| s.exec_buffers_mut().set_live(0)).unwrap();
    data(&mut g, GL_ARRAY_BUFFER, buf::MAX_SIZE as GLsizeiptr, NULL, GL_DYNAMIC_DRAW);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    // A failed staging copy, after reclaiming, is GL_OUT_OF_MEMORY too.
    let bytes = [5u8; 8];
    format::fail_staging(2);
    data(&mut g, GL_ARRAY_BUFFER, 8, bytes.as_ptr().cast(), GL_STATIC_DRAW);
    assert_eq!(error(&mut g), GL_OUT_OF_MEMORY);
    assert_eq!(param(&mut g, GL_ARRAY_BUFFER, GL_BUFFER_SIZE), Some(buf::MAX_SIZE as i32));
}

#[test]
fn delete_bound_buffer_unbinds_everywhere_in_context() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (doomed, kept) = (gen_one(&mut g), gen_one(&mut g));
    bind(&mut g, GL_ARRAY_BUFFER, doomed);
    for index in [0, 5, 15] {
        state(&mut g, |s| s.vertex_attrib_pointer(index, 3, GL_FLOAT, false, 12, 64)).unwrap();
    }
    bind(&mut g, GL_ARRAY_BUFFER, kept);
    state(&mut g, |s| s.vertex_attrib_pointer(7, 2, GL_FLOAT, false, 0, 8)).unwrap();
    bind(&mut g, GL_ARRAY_BUFFER, doomed);
    bind(&mut g, GL_ELEMENT_ARRAY_BUFFER, doomed);
    let attrib_buffer = |g: &mut Gl, index| {
        let v = state(g, |s| s.vertex_attrib_query(index, GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING)).unwrap().unwrap();
        v.integers().0[0]
    };
    assert_eq!(attrib_buffer(&mut g, 5), doomed as i32);
    unsafe { delete_buffers(&mut g, 1, &doomed) };
    assert_eq!(error(&mut g), GL_NO_ERROR);
    // §2.9: every binding to it in the current context reverts to 0: both
    // targets and each vertex attribute array's. The others keep theirs.
    assert_eq!(ints(&mut g, GL_ARRAY_BUFFER_BINDING), [0]);
    assert_eq!(ints(&mut g, GL_ELEMENT_ARRAY_BUFFER_BINDING), [0]);
    for index in [0, 5, 15] {
        assert_eq!(attrib_buffer(&mut g, index), 0, "attrib {index}");
    }
    assert_eq!(attrib_buffer(&mut g, 7), kept as i32);
    assert_eq!(is_buffer(&mut g, kept), GL_TRUE);
}

#[test]
fn client_memory_overwritten_after_call_is_not_seen() {
    // Plan review focus 1: the application may reuse its pointer as soon
    // as the call returns, and the GPU reads the upload later.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_ARRAY_BUFFER, name);
    let mut client = vec![7u8; 32];
    let client_addr = client.as_ptr() as u64;
    data(&mut g, GL_ARRAY_BUFFER, 32, client.as_ptr().cast(), GL_STATIC_DRAW);
    client.fill(0x55);
    sub(&mut g, GL_ARRAY_BUFFER, 8, 4, client.as_ptr().cast());
    client.fill(0x99);
    drop(client);
    assert_eq!(error(&mut g), GL_NO_ERROR);
    // Several flushes later (FakeDevice checks every unread stream and
    // upload at each), the device reads what each call saw.
    for _ in 0..3 {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        flush(&mut g);
    }
    assert_eq!(g.dev.reads(), [vec![7u8; 32], vec![0x55; 4]]);
    let reads: Vec<Buffer> =
        g.submits().into_iter().flat_map(|(_, b)| b).filter(|b| b.access == KGPU_ACCESS_READ).collect();
    // Both in the submission's one staging arena entry (slice review S1).
    assert_eq!(reads.len(), 1);
    assert!(reads.iter().all(|b| b.addr != client_addr), "staged, not the caller's memory");
    finish(&mut g);
    assert!(diags().is_empty());
}

#[test]
fn queries_make_no_device_calls() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_ARRAY_BUFFER, name);
    data(&mut g, GL_ARRAY_BUFFER, 4, NULL, GL_STREAM_DRAW);
    flush(&mut g);
    let calls = g.dev.calls();
    let mut more = [0; 8];
    unsafe { gen_buffers(&mut g, 8, more.as_mut_ptr()) };
    let _ = is_buffer(&mut g, name);
    let _ = is_buffer(&mut g, more[0]);
    for pname in [GL_BUFFER_SIZE, GL_BUFFER_USAGE] {
        let _ = param(&mut g, GL_ARRAY_BUFFER, pname);
        let _ = param(&mut g, GL_ELEMENT_ARRAY_BUFFER, pname);
    }
    let _ = ints(&mut g, GL_ARRAY_BUFFER_BINDING);
    let _ = ints(&mut g, GL_ELEMENT_ARRAY_BUFFER_BINDING);
    // Binding, errors and empty updates make none either.
    bind(&mut g, GL_ELEMENT_ARRAY_BUFFER, more[1]);
    data(&mut g, 0, 4, NULL, GL_STREAM_DRAW);
    sub(&mut g, GL_ARRAY_BUFFER, 0, 0, NULL);
    unsafe { delete_buffers(&mut g, 1, &more[2]) };
    let _ = error(&mut g);
    assert_eq!(g.dev.calls(), calls);
}

/// The driver's copy of buffer `name`'s store, if it keeps one.
fn shadow(g: &mut Gl, name: GLuint) -> Option<Vec<u8>> {
    with_context(g, |c, _| c.gl.buffer(name).contents().map(<[u8]>::to_vec)).unwrap()
}

#[test]
fn only_element_bound_uploads_keep_a_shadow() {
    // Ruling F8b: the driver copies a store only where it scans indices,
    // a store specified while bound to ELEMENT_ARRAY_BUFFER, and says so
    // in the record's target hint; sub-data keeps a copy current.
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let (a, e) = (gen_one(&mut g), gen_one(&mut g));
    bind(&mut g, GL_ARRAY_BUFFER, a);
    bind(&mut g, GL_ELEMENT_ARRAY_BUFFER, e);
    flush(&mut g);
    let from = g.dev.log().len();
    let bytes = [1u8, 2, 3, 4];
    data(&mut g, GL_ARRAY_BUFFER, 4, bytes.as_ptr().cast(), GL_STATIC_DRAW);
    data(&mut g, GL_ELEMENT_ARRAY_BUFFER, 4, bytes.as_ptr().cast(), GL_STATIC_DRAW);
    assert_eq!((shadow(&mut g, a), shadow(&mut g, e)), (None, Some(vec![1, 2, 3, 4])));
    sub(&mut g, GL_ELEMENT_ARRAY_BUFFER, 1, 2, [9u8, 8].as_ptr().cast());
    sub(&mut g, GL_ARRAY_BUFFER, 1, 2, [9u8, 8].as_ptr().cast());
    assert_eq!((shadow(&mut g, a), shadow(&mut g, e)), (None, Some(vec![1, 9, 8, 4])));
    // A copy, once kept, is kept: a store specified at ARRAY_BUFFER
    // later, without data, is copied as zeros.
    bind(&mut g, GL_ARRAY_BUFFER, e);
    data(&mut g, GL_ARRAY_BUFFER, 2, NULL, GL_DYNAMIC_DRAW);
    assert_eq!(shadow(&mut g, e), Some(vec![0, 0]));
    // An empty store holds nothing to copy.
    bind(&mut g, GL_ARRAY_BUFFER, a);
    data(&mut g, GL_ARRAY_BUFFER, 0, NULL, GL_DYNAMIC_DRAW);
    assert_eq!(shadow(&mut g, a), Some(vec![]));
    flush(&mut g);
    let (other, element) = (buf::ARRAY_BUFFER, buf::ELEMENT_ARRAY_BUFFER);
    assert_eq!(
        commands_since(&g, from),
        [
            Command::BufferCreate { buffer: 1 },
            Command::BufferData { buffer: 1, size: 4, usage: GL_STATIC_DRAW, src: 0, target: other, src_offset: 0 },
            Command::BufferCreate { buffer: 2 },
            Command::BufferData { buffer: 2, size: 4, usage: GL_STATIC_DRAW, src: 0, target: element, src_offset: 4 },
            Command::BufferSubData { buffer: 2, offset: 1, size: 2, src: 0, src_offset: 8 },
            Command::BufferSubData { buffer: 1, offset: 1, size: 2, src: 0, src_offset: 10 },
            Command::BufferData { buffer: 2, size: 2, usage: GL_DYNAMIC_DRAW, src: buf::NO_SOURCE, target: other, src_offset: 0 },
            Command::BufferData { buffer: 1, size: 0, usage: GL_DYNAMIC_DRAW, src: buf::NO_SOURCE, target: other, src_offset: 0 },
        ]
    );
    // The uploads are the client's bytes, staged from client memory.
    assert_eq!(g.dev.reads()[g.dev.reads().len() - 4..], [vec![1, 2, 3, 4], vec![1, 2, 3, 4], vec![9, 8], vec![9, 8]]);
    assert!(diags().is_empty());
}

#[test]
fn uploads_pack_into_staging_arena_chunks() {
    // Slice review S1: small uploads share a chunk of at most ARENA_CHUNK
    // bytes, each at its offset; one of ARENA_CHUNK bytes or more is a
    // chunk of its own and leaves the open chunk open; one the open chunk
    // cannot hold starts the next. Each chunk is one READ entry, its
    // address written at the flush.
    use super::cmdbuf::ARENA_CHUNK;
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let name = gen_one(&mut g);
    bind(&mut g, GL_ARRAY_BUFFER, name);
    let size = 3 * ARENA_CHUNK;
    data(&mut g, GL_ARRAY_BUFFER, size as GLsizeiptr, NULL, GL_STREAM_DRAW);
    flush(&mut g);
    let from = g.dev.log().len();
    let reads = g.dev.reads().len();
    let parts: [Vec<u8>; 4] = [vec![1; 16], vec![2; ARENA_CHUNK + 8], vec![3; 16], vec![4; ARENA_CHUNK - 16]];
    let mut at = 0;
    for part in &parts {
        sub(&mut g, GL_ARRAY_BUFFER, at, part.len() as GLsizeiptr, part.as_ptr().cast());
        at += part.len() as GLintptr;
    }
    assert_eq!(error(&mut g), GL_NO_ERROR);
    flush(&mut g);
    let (commands, buffers) = g.submits().pop().unwrap();
    assert!(g.dev.log()[from..].iter().filter(|c| matches!(c, Call::Submit { .. })).count() == 1);
    let sources: Vec<(u32, u32)> = commands
        .iter()
        .filter_map(|c| match *c {
            Command::BufferSubData { src, src_offset, .. } => Some((src, src_offset)),
            _ => None,
        })
        .collect();
    assert_eq!(sources, [(0, 0), (1, 0), (0, 16), (2, 0)]);
    let lens: Vec<u32> = buffers.iter().map(|b| b.len).collect();
    assert_eq!(lens, [32, ARENA_CHUNK as u32 + 8, ARENA_CHUNK as u32 - 16]);
    assert!(buffers.iter().all(|b| b.access == KGPU_ACCESS_READ && b.addr != 0));
    // The GPU reads each upload's own bytes.
    assert_eq!(g.dev.reads()[reads..], parts);
}
