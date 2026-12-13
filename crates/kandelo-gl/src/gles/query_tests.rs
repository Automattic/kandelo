//! Query objects over `FakeDevice` (OpenGL ES 3.0.6 §2.14, §6.1.7): the
//! names and objects, the errors in dEQP's order, the occlusion records
//! and the waits behind their results, and a lost context's answers.

use super::draw::draw_arrays;
use super::draw_tests::{sent_since, triangle};
use super::es3::*;
use super::es3_state::get_query;
use super::query::*;
use super::tests::{Gl, diags};
use super::*;
use crate::kgpu::{Call, FakeOp, KGPU_ACCESS_WRITE};
use kgpu_stream::query::NO_RESULT;
use std::vec::Vec;

const TRIANGLES: GLenum = 4;
const ETIME: i32 = -62;
const EIO: i32 = -5;

fn names(g: &mut Gl, n: usize) -> Vec<GLuint> {
    let mut ids = std::vec![0; n];
    unsafe { gen_queries(g, n as GLsizei, ids.as_mut_ptr()) };
    ids
}

fn delete(g: &mut Gl, ids: &[GLuint]) {
    unsafe { delete_queries(g, ids.len() as GLsizei, ids.as_ptr()) };
}

/// `glGetQueryObjectuiv`'s answer, `None` if it wrote nothing.
fn object(g: &mut Gl, id: GLuint, pname: GLenum) -> Option<GLuint> {
    let mut value = 0xdead_beef;
    unsafe { get_query_objectuiv(g, id, pname, &mut value) };
    (value != 0xdead_beef).then_some(value)
}

#[track_caller]
fn error_is(g: &mut Gl, error: GLenum) {
    assert_eq!(get_error(g), error);
}

/// The waits made since log entry `from`: (seqno, timeout).
fn waits_since(g: &Gl, from: usize) -> Vec<(u64, i64)> {
    g.dev.log()[from..]
        .iter()
        .filter_map(|c| match c {
            Call::Wait { seqno, timeout_ns, .. } => Some((*seqno, *timeout_ns)),
            _ => None,
        })
        .collect()
}

#[test]
fn query_names_objects_and_errors_follow_the_specification() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let mut ids = [0; 1];
    unsafe { gen_queries(&mut g, -1, ids.as_mut_ptr()) };
    error_is(&mut g, GL_INVALID_VALUE);
    let ids = names(&mut g, 3);
    assert!(ids.iter().all(|&id| id != 0) && ids[0] != ids[1] && ids[1] != ids[2]);
    // A generated name is no query until a begin makes its object.
    assert_eq!(is_query(&mut g, ids[0]), GL_FALSE);
    assert_eq!(is_query(&mut g, 0), GL_FALSE);

    // glBeginQuery, as es3fNegativeFragmentApiTests' begin_query orders it.
    begin_query(&mut g, 0xffff_ffff, ids[0]);
    error_is(&mut g, GL_INVALID_ENUM);
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED, ids[0]);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(is_query(&mut g, ids[0]), GL_TRUE);
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED, ids[1]);
    error_is(&mut g, GL_INVALID_OPERATION);
    // The two occlusion targets are one target for being active.
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED_CONSERVATIVE, ids[1]);
    error_is(&mut g, GL_INVALID_OPERATION);
    begin_query(&mut g, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, ids[1]);
    error_is(&mut g, GL_NO_ERROR);
    begin_query(&mut g, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, ids[2]);
    error_is(&mut g, GL_INVALID_OPERATION);
    // GL_CURRENT_QUERY names the query begun for exactly that target.
    assert_eq!(get_query(&mut g, GL_ANY_SAMPLES_PASSED, GL_CURRENT_QUERY), Some(ids[0] as GLint));
    assert_eq!(get_query(&mut g, GL_ANY_SAMPLES_PASSED_CONSERVATIVE, GL_CURRENT_QUERY), Some(0));
    assert_eq!(get_query(&mut g, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, GL_CURRENT_QUERY), Some(ids[1] as GLint));
    // An active query has no result to ask for.
    assert_eq!(object(&mut g, ids[0], GL_QUERY_RESULT_AVAILABLE), None);
    error_is(&mut g, GL_INVALID_OPERATION);
    // An end of the other occlusion target ends nothing.
    end_query(&mut g, GL_ANY_SAMPLES_PASSED_CONSERVATIVE);
    error_is(&mut g, GL_INVALID_OPERATION);
    end_query(&mut g, GL_ANY_SAMPLES_PASSED);
    end_query(&mut g, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN);
    error_is(&mut g, GL_NO_ERROR);
    for target in [GL_ANY_SAMPLES_PASSED, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN] {
        assert_eq!(get_query(&mut g, target, GL_CURRENT_QUERY), Some(0));
    }
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED, 0);
    error_is(&mut g, GL_INVALID_OPERATION);
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED, 0xffff_ffff);
    error_is(&mut g, GL_INVALID_OPERATION);
    delete(&mut g, &[ids[2]]);
    error_is(&mut g, GL_NO_ERROR);
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED, ids[2]);
    error_is(&mut g, GL_INVALID_OPERATION);
    // An active name under another target, and a query of another target.
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED, ids[0]);
    begin_query(&mut g, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, ids[0]);
    error_is(&mut g, GL_INVALID_OPERATION);
    end_query(&mut g, GL_ANY_SAMPLES_PASSED);
    begin_query(&mut g, GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, ids[0]);
    error_is(&mut g, GL_INVALID_OPERATION);
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED_CONSERVATIVE, ids[0]);
    error_is(&mut g, GL_INVALID_OPERATION);

    // glEndQuery.
    end_query(&mut g, 0xffff_ffff);
    error_is(&mut g, GL_INVALID_ENUM);
    end_query(&mut g, GL_ANY_SAMPLES_PASSED);
    error_is(&mut g, GL_INVALID_OPERATION);

    // glGetQueryiv and glGetQueryObjectuiv.
    assert_eq!(get_query(&mut g, GL_ANY_SAMPLES_PASSED, 0xffff_ffff), None);
    error_is(&mut g, GL_INVALID_ENUM);
    assert_eq!(object(&mut g, 0xffff_ffff, GL_QUERY_RESULT_AVAILABLE), None);
    error_is(&mut g, GL_INVALID_OPERATION);
    let fresh = names(&mut g, 1)[0];
    assert_eq!(object(&mut g, fresh, GL_QUERY_RESULT_AVAILABLE), None);
    error_is(&mut g, GL_INVALID_OPERATION);
    assert_eq!(object(&mut g, ids[0], 0xffff_ffff), None);
    error_is(&mut g, GL_INVALID_ENUM);
    // A transform feedback query's result is known at its end.
    assert_eq!(object(&mut g, ids[1], GL_QUERY_RESULT_AVAILABLE), Some(1));
    assert_eq!(object(&mut g, ids[1], GL_QUERY_RESULT), Some(0));

    unsafe { delete_queries(&mut g, -1, ids.as_ptr()) };
    error_is(&mut g, GL_INVALID_VALUE);
    delete(&mut g, &[0, ids[0], ids[1], 0xffff_ffff, fresh]);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(is_query(&mut g, ids[0]), GL_FALSE);
    assert!(diags().is_empty());

    // An ES 2.0 context has none of it.
    let (mut g2, _) = Gl::current_pbuffer(4, 4);
    assert_eq!(names(&mut g2, 1), [0]);
    error_is(&mut g2, GL_INVALID_OPERATION);
    begin_query(&mut g2, GL_ANY_SAMPLES_PASSED, 1);
    error_is(&mut g2, GL_INVALID_OPERATION);
    assert_eq!(is_query(&mut g2, 1), GL_FALSE);
    error_is(&mut g2, GL_INVALID_OPERATION);
}

#[test]
fn an_occlusion_query_is_answered_by_its_end_record_once_the_submission_retires() {
    let (mut g, _) = Gl::current_es3(4, 4);
    triangle(&mut g);
    let id = names(&mut g, 1)[0];
    let from = g.dev.calls();
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED_CONSERVATIVE, id);
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    end_query(&mut g, GL_ANY_SAMPLES_PASSED_CONSERVATIVE);
    error_is(&mut g, GL_NO_ERROR);
    // Nothing is submitted until a result is asked for.
    assert_eq!(g.dev.calls(), from);
    g.dev.query_result = 1;
    // Asking whether it is available submits the end, so it completes,
    // and polls without waiting.
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(object(&mut g, id, GL_QUERY_RESULT_AVAILABLE), Some(0));
    let Some(Call::Submit { commands, buffers, .. }) =
        g.dev.log()[from..].iter().find(|c| matches!(c, Call::Submit { .. }))
    else {
        panic!("the end was submitted")
    };
    let target = GL_ANY_SAMPLES_PASSED_CONSERVATIVE;
    let at = commands.iter().position(|c| *c == Command::QueryBegin { target }).expect("the begin");
    assert!(matches!(commands[at + 1..].iter().find(|c| matches!(c, Command::Draw { .. })), Some(_)));
    let Some(&Command::QueryEnd { target: ended, dst }) = commands.last() else { panic!("the end is last") };
    assert_eq!(ended, target);
    assert_eq!((buffers[dst as usize].len, buffers[dst as usize].access), (4, KGPU_ACCESS_WRITE));
    let seqno = match g.dev.log()[from..].iter().find(|c| matches!(c, Call::Wait { .. })) {
        Some(Call::Wait { seqno, timeout_ns: 0, .. }) => *seqno,
        other => panic!("a zero-timeout poll, not {other:?}"),
    };
    // The result waits for that submission, and reads what it wrote.
    let from = g.dev.calls();
    assert_eq!(object(&mut g, id, GL_QUERY_RESULT), Some(1));
    assert_eq!(waits_since(&g, from), [(seqno, -1)]);
    // Retired: answered with no kgpu call.
    let from = g.dev.calls();
    assert_eq!(object(&mut g, id, GL_QUERY_RESULT_AVAILABLE), Some(1));
    assert_eq!(object(&mut g, id, GL_QUERY_RESULT), Some(1));
    assert_eq!(g.dev.calls(), from);

    // The object's next query has its own result.
    g.dev.query_result = 0;
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED_CONSERVATIVE, id);
    end_query(&mut g, GL_ANY_SAMPLES_PASSED_CONSERVATIVE);
    assert_eq!(object(&mut g, id, GL_QUERY_RESULT), Some(0));
    error_is(&mut g, GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn deleting_an_active_occlusion_query_ends_it_and_a_pending_result_outlives_its_query() {
    let (mut g, _) = Gl::current_es3(4, 4);
    triangle(&mut g);
    let ids = names(&mut g, 2);
    let from = g.dev.calls();
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED, ids[0]);
    delete(&mut g, &[ids[0]]);
    error_is(&mut g, GL_NO_ERROR);
    assert_eq!(get_query(&mut g, GL_ANY_SAMPLES_PASSED, GL_CURRENT_QUERY), Some(0));
    let target = GL_ANY_SAMPLES_PASSED;
    assert_eq!(
        sent_since(&mut g, from),
        [Command::QueryBegin { target }, Command::QueryEnd { target, dst: NO_RESULT }]
    );
    // A query deleted while its result is still to be written: the word
    // stays the submission's until it retires, when the GPU writes it.
    g.dev.query_result = 1;
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED, ids[1]);
    end_query(&mut g, GL_ANY_SAMPLES_PASSED);
    flush(&mut g);
    delete(&mut g, &[ids[1]]);
    finish(&mut g);
    error_is(&mut g, GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn a_lost_context_ends_a_poll_and_writes_no_result() {
    let (mut g, _) = Gl::current_es3(4, 4);
    triangle(&mut g);
    let ids = names(&mut g, 2);
    begin_query(&mut g, GL_ANY_SAMPLES_PASSED, ids[0]);
    draw_arrays(&mut g, TRIANGLES, 0, 3);
    end_query(&mut g, GL_ANY_SAMPLES_PASSED);
    // The renderer is lost while the result is awaited.
    g.dev.fail_next(FakeOp::Wait, EIO);
    assert_eq!(object(&mut g, ids[0], GL_QUERY_RESULT), None);
    // GL_KHR_robustness: a poll ends; a result is never written.
    assert_eq!(object(&mut g, ids[0], GL_QUERY_RESULT_AVAILABLE), Some(1));
    assert_eq!(object(&mut g, ids[0], GL_QUERY_RESULT), None);
    assert_eq!(object(&mut g, ids[1], GL_QUERY_RESULT_AVAILABLE), Some(1));
    diags();
}
