//! Transform feedback objects and capture over `FakeDevice` (OpenGL ES
//! 3.0.6 §2.15, §6.1.11, §6.1.12): the objects and their own buffer
//! bindings, the sessions and the errors around them, the vertices each
//! draw writes and the overflow it is refused for, the `FeedbackDraw`
//! records a capture is sent as, the cases skipped or refused, and the
//! read-back of the buffers a capture wrote.

use super::buffer_es3_tests::{contents, exec, gpu_store};
use super::draw::{draw_arrays, draw_arrays_instanced, draw_elements};
use super::draw_tests::{array_buffer, floats, sent_since};
use super::es3::*;
use super::es3_state::{bind_buffer_base, bind_buffer_range, get_integer_i};
use super::feedback::*;
use super::tests::{Gl, diags, ints};
use super::*;
use core::ffi::c_char;
use kgpu_stream::{FeedbackDraw, FeedbackRange, draw::FEEDBACK_POINTS};
use std::ffi::CString;
use std::format;
use std::sync::Mutex;
use std::vec::Vec;

const POINTS: GLenum = 0;
const LINES: GLenum = 1;
const TRIANGLES: GLenum = 4;

/// Reads `p` (location 0) and `q` (location 1); writes `v` (vec4) and
/// `a` (vec2).
const VS: &str = "#version 300 es\nin vec4 p;\nin vec4 q;\nout vec4 v;\nout vec2 a;\n\
                  void main() { gl_Position = p; v = q; a = vec2(1.0, 2.0); }\n";
const FS: &str = "#version 300 es\nprecision mediump float;\nout vec4 color;\nvoid main() { color = vec4(1.0); }\n";

/// A linked program capturing `names` in `mode`, `p` and `q` bound to
/// locations 0 and 1, not in use.
fn capturing(g: &mut Gl, names: &[&str], mode: GLenum) -> GLuint {
    let shader = |g: &mut Gl, kind, text: &str| {
        let s = create_shader(g, kind);
        let text = CString::new(text).unwrap();
        let ptr: *const c_char = text.as_ptr();
        unsafe { shader_source(g, s, 1, &ptr, core::ptr::null()) };
        compile_shader(g, s);
        s
    };
    let (v, f) = (shader(g, GL_VERTEX_SHADER, VS), shader(g, GL_FRAGMENT_SHADER, FS));
    let program = create_program(g);
    attach_shader(g, program, v);
    attach_shader(g, program, f);
    for (i, name) in ["p", "q"].iter().enumerate() {
        let name = CString::new(*name).unwrap();
        unsafe { bind_attrib_location(g, program, i as GLuint, name.as_ptr()) };
    }
    let owned: Vec<CString> = names.iter().map(|n| CString::new(*n).unwrap()).collect();
    let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    unsafe { transform_feedback_varyings(g, program, ptrs.len() as GLsizei, ptrs.as_ptr(), mode) };
    link_program(g, program);
    assert_eq!(get_error(g), GL_NO_ERROR);
    program
}

/// An ES 3.0 context drawing `program`, with arrays `p` and `q` enabled
/// from one buffer holding 8 vertices of each.
fn setup(names: &[&str], mode: GLenum) -> (Gl, GLuint) {
    let (mut g, _) = Gl::current_es3(4, 4);
    let program = capturing(&mut g, names, mode);
    use_program(&mut g, program);
    array_buffer(&mut g, &floats(&[0.5; 64]));
    for i in 0..2 {
        state(&mut g, |s| s.vertex_attrib_pointer(i, 4, GL_FLOAT, false, 32, 16 * i as usize)).unwrap();
        state(&mut g, |s| s.enable_vertex_attrib_array(i, true)).unwrap();
    }
    flush(&mut g);
    (g, program)
}

fn gen_names(g: &mut Gl, n: usize) -> Vec<GLuint> {
    let mut ids = std::vec![0; n];
    unsafe { gen_transform_feedbacks(g, n as GLsizei, ids.as_mut_ptr()) };
    ids
}

fn delete(g: &mut Gl, ids: &[GLuint]) {
    unsafe { delete_transform_feedbacks(g, ids.len() as GLsizei, ids.as_ptr()) };
}

/// A buffer of `size` bytes, no data, bound to the generic transform
/// feedback binding.
fn tf_buffer(g: &mut Gl, size: usize) -> GLuint {
    let mut name = 0;
    unsafe { gen_buffers(g, 1, &mut name) };
    super::vertex_array::bind_buffer(g, GL_TRANSFORM_FEEDBACK_BUFFER, name);
    unsafe { buffer_data(g, GL_TRANSFORM_FEEDBACK_BUFFER, size as GLsizeiptr, core::ptr::null(), GL_STATIC_READ) };
    name
}

fn boolean(g: &mut Gl, pname: GLenum) -> bool {
    get(g, pname).unwrap().booleans().0[0] == GL_TRUE
}

/// `GL_TRANSFORM_FEEDBACK_ACTIVE` and `GL_TRANSFORM_FEEDBACK_PAUSED`.
fn session(g: &mut Gl) -> (bool, bool) {
    (boolean(g, GL_TRANSFORM_FEEDBACK_ACTIVE), boolean(g, GL_TRANSFORM_FEEDBACK_PAUSED))
}

#[track_caller]
fn error_is(g: &mut Gl, error: GLenum) {
    assert_eq!(get_error(g), error);
}

fn primitives(g: &mut Gl) -> Option<u64> {
    state(g, |s| s.feedback().primitives_written()).unwrap()
}

/// The transform feedback records submitted since `from`, and the draws.
fn draws_since(g: &mut Gl, from: usize) -> Vec<Command> {
    sent_since(g, from)
        .into_iter()
        .filter(|c| {
            matches!(c, Command::FeedbackDraw(_) | Command::Draw { .. } | Command::DrawInstanced { .. })
                || matches!(c, Command::AttribDetach { .. })
        })
        .collect()
}

fn ranges(list: &[(u32, u32, u32)]) -> [FeedbackRange; FEEDBACK_POINTS] {
    let mut out = [FeedbackRange::default(); FEEDBACK_POINTS];
    for (r, &(buffer, offset, size)) in out.iter_mut().zip(list) {
        *r = FeedbackRange { buffer, offset, size };
    }
    out
}

#[test]
fn objects_are_made_bound_and_deleted() {
    let (mut g, _) = Gl::current_es3(4, 4);
    assert_eq!(ints(&mut g, GL_TRANSFORM_FEEDBACK_BINDING), [0]);
    let mut id = 0;
    unsafe { gen_transform_feedbacks(&mut g, -1, &mut id) };
    error_is(&mut g, GL_INVALID_VALUE);
    let ids = gen_names(&mut g, 2);
    assert!(ids[0] != 0 && ids[1] != 0 && ids[0] != ids[1], "{ids:?}");
    // An object exists from its first bind (§2.15.1); 0 never is one.
    for id in [0, ids[0], ids[1], 77] {
        assert_eq!(is_transform_feedback(&mut g, id), GL_FALSE);
    }
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, ids[0]);
    error_is(&mut g, GL_INVALID_ENUM);
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, 77);
    error_is(&mut g, GL_INVALID_OPERATION);
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, ids[0]);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(is_transform_feedback(&mut g, ids[0]), GL_TRUE);
    assert_eq!(ints(&mut g, GL_TRANSFORM_FEEDBACK_BINDING), [ids[0] as i32]);
    assert_eq!(gen_names(&mut g, 1)[0], ids[1] + 1, "a name in use is not handed out again");

    // Each object has its own indexed bindings; the generic binding is
    // the context's.
    let a = tf_buffer(&mut g, 64);
    bind_buffer_range(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 1, a, 16, 32);
    let indexed = |g: &mut Gl, pname, i| get_integer_i(g, pname, i).unwrap();
    assert_eq!(indexed(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER_BINDING, 1), a as i64);
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, 0);
    assert_eq!(indexed(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER_BINDING, 1), 0);
    assert_eq!(ints(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER_BINDING), [a as i32]);
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, ids[0]);
    assert_eq!(
        [GL_TRANSFORM_FEEDBACK_BUFFER_BINDING, GL_TRANSFORM_FEEDBACK_BUFFER_START, GL_TRANSFORM_FEEDBACK_BUFFER_SIZE]
            .map(|p| indexed(&mut g, p, 1)),
        [a as i64, 16, 32]
    );

    // A deleted buffer leaves the bound object; an unbound one keeps it,
    // under the name it was deleted under (an orphan).
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, a);
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, 0);
    let b = tf_buffer(&mut g, 16);
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, b);
    unsafe { delete_buffers(&mut g, 2, [a, b].as_ptr()) };
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(indexed(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER_BINDING, 0), 0);
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, ids[0]);
    assert_eq!(indexed(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER_BINDING, 0), a as i64);
    assert_eq!(indexed(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER_BINDING, 1), a as i64);

    // Deleting the bound object binds the default one; unused and
    // reserved names are let go of; a negative count is refused.
    delete(&mut g, &[-1i32 as GLuint]);
    error_is(&mut g, GL_NO_ERROR);
    unsafe { delete_transform_feedbacks(&mut g, -1, ids.as_ptr()) };
    error_is(&mut g, GL_INVALID_VALUE);
    flush(&mut g);
    let from = g.dev.log().len();
    delete(&mut g, &[0, ids[0], ids[1]]);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(ints(&mut g, GL_TRANSFORM_FEEDBACK_BINDING), [0]);
    assert_eq!(is_transform_feedback(&mut g, ids[0]), GL_FALSE);
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, ids[1]);
    error_is(&mut g, GL_INVALID_OPERATION);
    // The orphan only the deleted object held is destroyed.
    let sent = sent_since(&mut g, from);
    assert_eq!(sent.iter().filter(|c| matches!(c, Command::BufferDestroy { .. })).count(), 1, "{sent:?}");

    // ES 2.0 has none of it.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    let mut id = 0;
    unsafe { gen_transform_feedbacks(&mut g2, 1, &mut id) };
    error_is(&mut g2, GL_INVALID_OPERATION);
    bind_transform_feedback(&mut g2, GL_TRANSFORM_FEEDBACK, 0);
    error_is(&mut g2, GL_INVALID_OPERATION);
    assert_eq!(is_transform_feedback(&mut g2, 0), GL_FALSE);
    error_is(&mut g2, GL_INVALID_OPERATION);
    for f in [|g: &mut Gl| begin_transform_feedback(g, POINTS), end_transform_feedback, |g: &mut Gl| {
        pause_transform_feedback(g, true)
    }] {
        f(&mut g2);
        error_is(&mut g2, GL_INVALID_OPERATION);
    }
    for pname in [GL_TRANSFORM_FEEDBACK_BINDING, GL_TRANSFORM_FEEDBACK_ACTIVE, GL_TRANSFORM_FEEDBACK_PAUSED] {
        assert!(get(&mut g2, pname).is_none());
        error_is(&mut g2, GL_INVALID_ENUM);
    }
    assert!(diags().is_empty());
}

#[test]
fn sessions_follow_es3() {
    let (mut g, program) = setup(&["v", "a"], GL_SEPARATE_ATTRIBS);
    let ids = gen_names(&mut g, 2);
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, ids[0]);
    let buf = tf_buffer(&mut g, 64);
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, buf);
    error_is(&mut g, GL_NO_ERROR);
    // Only the three list modes; every point the program writes must
    // hold a buffer, and a program must capture something.
    for mode in [2, 3, 5, 6, 7] {
        begin_transform_feedback(&mut g, mode);
        error_is(&mut g, GL_INVALID_ENUM);
    }
    begin_transform_feedback(&mut g, TRIANGLES);
    error_is(&mut g, GL_INVALID_OPERATION);
    let other = tf_buffer(&mut g, 64);
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 1, other);
    use_program(&mut g, 0);
    begin_transform_feedback(&mut g, TRIANGLES);
    error_is(&mut g, GL_INVALID_OPERATION);
    let silent = capturing(&mut g, &[], GL_INTERLEAVED_ATTRIBS);
    use_program(&mut g, silent);
    begin_transform_feedback(&mut g, TRIANGLES);
    error_is(&mut g, GL_INVALID_OPERATION);
    use_program(&mut g, program);
    assert_eq!(session(&mut g), (false, false));
    for f in [end_transform_feedback, |g: &mut Gl| pause_transform_feedback(g, true), |g: &mut Gl| {
        pause_transform_feedback(g, false)
    }] {
        f(&mut g);
        error_is(&mut g, GL_INVALID_OPERATION);
    }

    begin_transform_feedback(&mut g, TRIANGLES);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(session(&mut g), (true, false));
    begin_transform_feedback(&mut g, POINTS);
    error_is(&mut g, GL_INVALID_OPERATION);
    pause_transform_feedback(&mut g, false);
    error_is(&mut g, GL_INVALID_OPERATION);
    // While it captures: no other object, program or link, no rebinding
    // a point, no indexed draw and no draw in another mode.
    let unpaused: [(&str, fn(&mut Gl)); 6] = [
        ("bind", |g| bind_transform_feedback(g, GL_TRANSFORM_FEEDBACK, 0)),
        ("use", |g| use_program(g, 0)),
        ("point", |g| bind_buffer_base(g, GL_TRANSFORM_FEEDBACK_BUFFER, 2, 0)),
        ("elements", |g| unsafe { draw_elements(g, TRIANGLES, 3, GL_UNSIGNED_BYTE, [0u8, 1, 2].as_ptr().cast()) }),
        ("mode", |g| draw_arrays(g, POINTS, 0, 3)),
        ("delete", |g| {
            let bound = state(g, |s| s.feedback().bound_name()).unwrap();
            delete(g, &[bound])
        }),
    ];
    for (what, f) in unpaused {
        f(&mut g);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{what}");
    }
    link_program(&mut g, program);
    error_is(&mut g, GL_INVALID_OPERATION);
    // A uniform buffer point is another target.
    bind_buffer_base(&mut g, GL_UNIFORM_BUFFER, 0, buf);
    error_is(&mut g, GL_NO_ERROR);

    // Paused, a draw is a plain draw of any kind, and another object or
    // program may be bound; the object stays active.
    pause_transform_feedback(&mut g, true);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(session(&mut g), (true, true));
    pause_transform_feedback(&mut g, true);
    error_is(&mut g, GL_INVALID_OPERATION);
    let from = g.dev.log().len();
    unsafe { draw_elements(&mut g, TRIANGLES, 3, GL_UNSIGNED_BYTE, [0u8, 1, 2].as_ptr().cast()) };
    draw_arrays(&mut g, POINTS, 0, 3);
    error_is(&mut g, GL_NO_ERROR);
    let sent = sent_since(&mut g, from);
    assert!(!sent.iter().any(|c| matches!(c, Command::FeedbackDraw(_))), "{sent:?}");
    // Still active, paused or not: no point rebinding, no deleting, no
    // relinking its program, from any object.
    bind_buffer_range(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, buf, 0, 16);
    error_is(&mut g, GL_INVALID_OPERATION);
    delete(&mut g, &[ids[0]]);
    error_is(&mut g, GL_INVALID_OPERATION);
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, ids[1]);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(session(&mut g), (false, false));
    link_program(&mut g, program);
    error_is(&mut g, GL_INVALID_OPERATION);
    // Another object's points may change, and the default object's.
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, buf);
    error_is(&mut g, GL_NO_ERROR);
    bind_transform_feedback(&mut g, GL_TRANSFORM_FEEDBACK, ids[0]);
    use_program(&mut g, silent);
    error_is(&mut g, GL_NO_ERROR);
    use_program(&mut g, program);
    pause_transform_feedback(&mut g, false);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(session(&mut g), (true, false));

    // Ending lets go of everything.
    end_transform_feedback(&mut g);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(session(&mut g), (false, false));
    assert_eq!(primitives(&mut g), None);
    end_transform_feedback(&mut g);
    error_is(&mut g, GL_INVALID_OPERATION);
    link_program(&mut g, program);
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 2, 0);
    delete(&mut g, &ids);
    error_is(&mut g, GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn draws_that_would_overflow_are_refused() {
    // Interleaved, a vertex writes v and a: 24 bytes at point 0.
    let (mut g, _) = setup(&["v", "a"], GL_INTERLEAVED_ATTRIBS);
    let buf = tf_buffer(&mut g, 24 * 7);
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, buf);
    begin_transform_feedback(&mut g, TRIANGLES);
    assert_eq!(primitives(&mut g), Some(0));
    // Only whole triangles are written: 5 vertices write 3.
    draw_arrays(&mut g, TRIANGLES, 0, 5);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(primitives(&mut g), Some(1));
    // Two instances of 3 write 6 of the 4 left.
    draw_arrays_instanced(&mut g, TRIANGLES, 0, 3, 2);
    error_is(&mut g, GL_INVALID_OPERATION);
    assert_eq!(primitives(&mut g), Some(1));
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    error_is(&mut g, GL_NO_ERROR);
    // One vertex is left; a draw that writes none fits.
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    error_is(&mut g, GL_INVALID_OPERATION);
    draw_arrays(&mut g, TRIANGLES, 0, 2);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(primitives(&mut g), Some(2));
    // Paused draws write nothing, so they never overflow.
    pause_transform_feedback(&mut g, true);
    draw_arrays(&mut g, TRIANGLES, 0, 6);
    error_is(&mut g, GL_NO_ERROR);
    pause_transform_feedback(&mut g, false);
    // Ending and beginning again starts at the binding's start.
    end_transform_feedback(&mut g);
    begin_transform_feedback(&mut g, LINES);
    draw_arrays_instanced(&mut g, LINES, 0, 3, 3);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(primitives(&mut g), Some(3));
    end_transform_feedback(&mut g);

    // A range binding holds its size, or what of it the store holds.
    for (start, size, fits) in [(24, 48, 2), (24 * 5, 24 * 4, 2), (24 * 8, 24, 0)] {
        bind_buffer_range(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, buf, start, size);
        begin_transform_feedback(&mut g, POINTS);
        error_is(&mut g, GL_NO_ERROR);
        draw_arrays(&mut g, POINTS, 0, fits + 1);
        assert_eq!(get_error(&mut g), GL_INVALID_OPERATION, "{start} {size}");
        if fits > 0 {
            draw_arrays(&mut g, POINTS, 0, fits);
            assert_eq!(get_error(&mut g), GL_NO_ERROR, "{start} {size}");
        }
        end_transform_feedback(&mut g);
    }

    // Separate, each point holds its own varying: v 16 bytes, a 8.
    let (mut g, _) = setup(&["v", "a"], GL_SEPARATE_ATTRIBS);
    let (v, a) = (tf_buffer(&mut g, 16 * 4), tf_buffer(&mut g, 8 * 3));
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, v);
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 1, a);
    begin_transform_feedback(&mut g, POINTS);
    draw_arrays(&mut g, POINTS, 0, 4);
    error_is(&mut g, GL_INVALID_OPERATION);
    draw_arrays(&mut g, POINTS, 0, 3);
    error_is(&mut g, GL_NO_ERROR);
    // A buffer mapped while the session writes it is refused (§2.10.3).
    pause_transform_feedback(&mut g, true);
    super::vertex_array::bind_buffer(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, v);
    assert!(!map_buffer_range(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, 16, GL_MAP_READ_BIT).is_null());
    pause_transform_feedback(&mut g, false);
    draw_arrays(&mut g, POINTS, 0, 1);
    error_is(&mut g, GL_INVALID_OPERATION);
    assert!(diags().is_empty());
}

#[test]
fn a_capture_is_one_record_per_draw() {
    let (mut g, _) = setup(&["v", "a"], GL_SEPARATE_ATTRIBS);
    let (v, a) = (tf_buffer(&mut g, 256), tf_buffer(&mut g, 128));
    bind_buffer_range(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, v, 32, 192);
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 1, a);
    let (ev, ea) = (exec(&mut g, v), exec(&mut g, a));
    begin_transform_feedback(&mut g, TRIANGLES);
    let from = g.dev.log().len();
    draw_arrays(&mut g, TRIANGLES, 1, 3);
    draw_arrays_instanced(&mut g, TRIANGLES, 0, 4, 2);
    // Paused, a draw is a plain draw.
    pause_transform_feedback(&mut g, true);
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    pause_transform_feedback(&mut g, false);
    // Discarding rasterization still captures.
    state(&mut g, |s| s.enable(GL_RASTERIZER_DISCARD, true)).unwrap();
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    error_is(&mut g, GL_NO_ERROR);
    let draw = |first, count, instances, discard, list: &[(u32, u32, u32)]| {
        Command::FeedbackDraw(FeedbackDraw { mode: TRIANGLES, first, count, instances, discard, ranges: ranges(list) })
    };
    assert_eq!(
        draws_since(&mut g, from),
        [
            draw(1, 3, 1, false, &[(ev, 32, 48), (ea, 0, 24)]),
            // 3 of 4 vertices, twice, from where the first draw left off.
            draw(0, 4, 2, false, &[(ev, 80, 96), (ea, 24, 48)]),
            Command::Draw { mode: TRIANGLES, first: 0, count: 3 },
            draw(0, 3, 1, true, &[(ev, 176, 48), (ea, 72, 24)]),
        ]
    );
    assert_eq!(primitives(&mut g), Some(4));
    // Without a capture, a discarded draw sends nothing.
    end_transform_feedback(&mut g);
    let from = g.dev.log().len();
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    assert_eq!(draws_since(&mut g, from), []);
    assert!(diags().is_empty());
}

#[test]
fn captured_buffers_are_read_back() {
    // A capture writes where the driver cannot see: the next map reads
    // the store back, as after glReadPixels into a pack buffer.
    let (mut g, _) = setup(&["v"], GL_INTERLEAVED_ATTRIBS);
    let buf = tf_buffer(&mut g, 64);
    // An index-hinted store keeps a shadow, so the test sees it dropped.
    super::vertex_array::bind_buffer(&mut g, GL_ELEMENT_ARRAY_BUFFER, buf);
    unsafe { buffer_data(&mut g, GL_ELEMENT_ARRAY_BUFFER, 64, [0x11u8; 64].as_ptr().cast(), GL_STATIC_DRAW) };
    assert!(contents(&mut g, buf).is_some());
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, buf);
    begin_transform_feedback(&mut g, POINTS);
    draw_arrays(&mut g, POINTS, 0, 2);
    end_transform_feedback(&mut g);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(contents(&mut g, buf), None);
    let mut expected = std::vec![0xA0; 32];
    expected.extend([0x11; 32]);
    assert_eq!(gpu_store(&mut g, buf), expected);
    let ptr = map_buffer_range(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, 64, GL_MAP_READ_BIT).cast::<u8>();
    assert!(!ptr.is_null());
    assert_eq!(unsafe { core::slice::from_raw_parts(ptr, 64) }, &expected[..]);
    assert_eq!(unmap_buffer(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER), GL_TRUE);
    assert!(diags().is_empty());
}

#[test]
fn webgl_double_bindings_are_detached_skipped_or_refused() {
    let (mut g, program) = setup(&["v", "a"], GL_SEPARATE_ATTRIBS);
    let (v, a) = (tf_buffer(&mut g, 256), tf_buffer(&mut g, 256));
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, v);
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 1, a);
    // Array 3, which the program does not read, points at a capture
    // buffer: it is let go of for the capture, and sent again after.
    super::vertex_array::bind_buffer(&mut g, GL_ARRAY_BUFFER, a);
    state(&mut g, |s| s.vertex_attrib_pointer(3, 4, GL_FLOAT, false, 0, 0)).unwrap();
    state(&mut g, |s| s.enable_vertex_attrib_array(3, true)).unwrap();
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    begin_transform_feedback(&mut g, TRIANGLES);
    flush(&mut g);
    let from = g.dev.log().len();
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    let sent = draws_since(&mut g, from);
    assert!(matches!(sent[..], [Command::AttribDetach { index: 3 }, Command::FeedbackDraw(_)]), "{sent:?}");
    pause_transform_feedback(&mut g, true);
    let from = g.dev.log().len();
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    let sent = sent_since(&mut g, from);
    assert!(sent.iter().any(|c| matches!(c, Command::AttribPointer(p) if p.index == 3)), "{sent:?}");
    pause_transform_feedback(&mut g, false);

    // An array the program reads from a capture buffer: skipped, once
    // reported, no GL error.
    state(&mut g, |s| s.vertex_attrib_pointer(1, 4, GL_FLOAT, false, 0, 0)).unwrap();
    let from = g.dev.log().len();
    diags();
    for _ in 0..2 {
        draw_arrays(&mut g, TRIANGLES, 0, 3);
        error_is(&mut g, GL_NO_ERROR);
    }
    assert_eq!(draws_since(&mut g, from), []);
    let d = diags();
    assert!(d.len() == 1 && d[0].contains(&format!("reads buffer {a} while transform feedback writes it")), "{d:?}");
    end_transform_feedback(&mut g);

    // Resumed under another program: skipped, once reported.
    let other = capturing(&mut g, &["v", "a"], GL_SEPARATE_ATTRIBS);
    super::vertex_array::bind_buffer(&mut g, GL_ARRAY_BUFFER, 0);
    array_buffer(&mut g, &floats(&[0.5; 64]));
    state(&mut g, |s| s.vertex_attrib_pointer(1, 4, GL_FLOAT, false, 32, 16)).unwrap();
    begin_transform_feedback(&mut g, TRIANGLES);
    pause_transform_feedback(&mut g, true);
    use_program(&mut g, other);
    pause_transform_feedback(&mut g, false);
    let from = g.dev.log().len();
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(draws_since(&mut g, from), []);
    let d = diags();
    assert!(d.len() == 1 && d[0].contains("resumed with another program"), "{d:?}");
    assert_eq!(primitives(&mut g), Some(0));
    pause_transform_feedback(&mut g, true);
    use_program(&mut g, program);
    end_transform_feedback(&mut g);

    // One buffer at two points a draw writes ends the process.
    bind_buffer_range(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 1, v, 128, 64);
    begin_transform_feedback(&mut g, TRIANGLES);
    error_is(&mut g, GL_NO_ERROR);
    let shared = Mutex::new(g);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| draw_arrays(&mut &shared, TRIANGLES, 0, 3)));
    assert!(r.is_err(), "the draw ran");
    assert_eq!(
        diags(),
        [
            "kandelo-gl: glDrawArrays: one buffer bound at two transform feedback binding points a draw writes, which \
             WebGL 2 refuses: capture into it not implemented\n"
        ]
    );
}

#[test]
fn a_primitives_written_query_counts_what_capturing_draws_write() {
    use super::query::{begin_query, end_query, gen_queries, get_query_objectuiv};
    let (mut g, _) = setup(&["v"], GL_INTERLEAVED_ATTRIBS);
    let buf = tf_buffer(&mut g, 16 * 64);
    bind_buffer_base(&mut g, GL_TRANSFORM_FEEDBACK_BUFFER, 0, buf);
    let mut ids = [0; 2];
    unsafe { gen_queries(&mut g, 2, ids.as_mut_ptr()) };
    let result = |g: &mut Gl, id: GLuint| {
        let mut value = 0;
        unsafe { get_query_objectuiv(g, id, GL_QUERY_RESULT, &mut value) };
        value
    };
    // A draw before the query is not counted, nor one while paused, nor
    // an uncapturing draw; a refused draw writes nothing.
    begin_transform_feedback(&mut g, TRIANGLES);
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    let from = g.dev.calls();
    begin_query(&mut g, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, ids[0]);
    draw_arrays_instanced(&mut g, TRIANGLES, 0, 6, 2);
    draw_arrays(&mut g, POINTS, 0, 3);
    error_is(&mut g, GL_INVALID_OPERATION);
    pause_transform_feedback(&mut g, true);
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    pause_transform_feedback(&mut g, false);
    // Only whole triangles: 5 vertices write one.
    draw_arrays(&mut g, TRIANGLES, 0, 5);
    error_is(&mut g, GL_NO_ERROR);
    end_query(&mut g, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN);
    error_is(&mut g, GL_NO_ERROR);
    // It counts across sessions, and needs no kgpu call to answer.
    end_transform_feedback(&mut g);
    begin_query(&mut g, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, ids[1]);
    begin_transform_feedback(&mut g, TRIANGLES);
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    end_transform_feedback(&mut g);
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    end_query(&mut g, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN);
    let calls = g.dev.calls();
    assert_eq!(result(&mut g, ids[0]), 5);
    assert_eq!(result(&mut g, ids[1]), 1);
    assert_eq!(g.dev.calls(), calls);
    assert!(calls >= from);
    error_is(&mut g, GL_NO_ERROR);
    assert!(diags().is_empty());
}
