//! OpenGL ES 3.0 sync objects over `FakeDevice` (ES 3.0.6 §5.2, §6.1.8):
//! fences on the context's submissions, the answers of each wait and
//! status query and the kgpu trips behind them, the errors dEQP-GLES3's
//! negative API cases check, waits outside the driver lock, a lost
//! context, handles that name no EGL object, and an ES 2.0 context.

use super::es3::*;
use super::sync::*;
use super::tests::{Gl, current_with, diags};
use super::*;
use crate::egl::{self, DISPLAY, EGLint};
use crate::kgpu::{Call, FakeDevice, FakeOp};
use std::sync::Mutex;
use std::vec::Vec;

const ETIME: i32 = -62;
const EIO: i32 = -5;

/// `glGetSynciv` of one value: `(length, value)` as written, each `None`
/// where the call wrote nothing.
fn synciv(g: &mut impl Gpu, sync: usize, pname: GLenum, count: GLsizei) -> (Option<GLsizei>, Option<GLint>) {
    let (mut length, mut value) = (-7, -7);
    unsafe { get_synciv(g, sync, pname, count, &mut length, &mut value) };
    ((length != -7).then_some(length), (value != -7).then_some(value))
}

fn status(g: &mut Gl, sync: usize) -> GLenum {
    synciv(g, sync, GL_SYNC_STATUS, 1).1.expect("a status") as GLenum
}

/// A fence after a queued clear: its handle and the submission it names.
fn fence_after_work(g: &mut Gl) -> (usize, u64) {
    clear(g, GL_COLOR_BUFFER_BIT);
    let before = g.dev.log().len();
    let sync = fence_sync(g, GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
    assert_ne!(sync, 0);
    assert_eq!(get_error(g), GL_NO_ERROR);
    assert!(matches!(g.dev.log()[before..], [Call::Submit { .. }]), "the fence flushed: {:?}", &g.dev.log()[before..]);
    let r = egl::current().unwrap().1;
    (sync, g.drv.context_mut(r).unwrap().cmds.last_seqno().unwrap())
}

#[test]
fn a_fence_flushes_and_follows_the_context_submission() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let kgpu = 2;
    let (sync, seqno) = fence_after_work(&mut g);
    assert_eq!(is_sync(&mut g, sync), GL_TRUE);
    // Its properties come from the model, with no kgpu trip.
    let calls = g.dev.calls();
    assert_eq!(synciv(&mut g, sync, GL_OBJECT_TYPE, 1), (Some(1), Some(GL_SYNC_FENCE as GLint)));
    assert_eq!(synciv(&mut g, sync, GL_SYNC_CONDITION, 4), (Some(1), Some(GL_SYNC_GPU_COMMANDS_COMPLETE as GLint)));
    assert_eq!(synciv(&mut g, sync, GL_SYNC_FLAGS, 1), (Some(1), Some(0)));
    // A count of 0 writes no value, and a length of 0.
    assert_eq!(synciv(&mut g, sync, GL_OBJECT_TYPE, 0), (Some(0), None));
    // NULL pointers are skipped.
    unsafe { get_synciv(&mut g, sync, GL_OBJECT_TYPE, 1, core::ptr::null_mut(), core::ptr::null_mut()) };
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(g.dev.calls(), calls);
    // The status polls with a zero timeout until the submission retires.
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(status(&mut g, sync), GL_UNSIGNALED);
    assert_eq!(g.dev.log()[calls..], [Call::Wait { context: kgpu, seqno, timeout_ns: 0 }]);
    assert_eq!(status(&mut g, sync), GL_SIGNALED);
    // Seen signaled, it answers from the model.
    let calls = g.dev.calls();
    assert_eq!(status(&mut g, sync), GL_SIGNALED);
    assert_eq!(g.dev.calls(), calls);
    // Nothing queued: the next fence names the same submission, which is
    // known to have retired, so it starts signaled without a kgpu trip.
    let again = fence_sync(&mut g, GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
    assert_ne!(again, sync);
    assert_eq!(status(&mut g, again), GL_SIGNALED);
    assert_eq!(g.dev.calls(), calls);
    // Deleted: the name is gone at once.
    delete_sync(&mut g, sync);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(is_sync(&mut g, sync), GL_FALSE);
    assert!(diags().is_empty());
}

#[test]
fn a_context_that_never_submitted_has_nothing_to_wait_for() {
    // A surfaceless ES 3.0 context, current with nothing queued.
    let (mut g, _) = Gl::current_es3(4, 4);
    let config = g.config();
    let c = g.drv.create_context(&mut g.dev, DISPLAY, config, egl::NO_HANDLE, &super::tests::ES3);
    assert_eq!(g.make_current(egl::NO_HANDLE, c), 1);
    let calls = g.dev.calls();
    let sync = fence_sync(&mut g, GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
    assert_ne!(sync, 0);
    assert_eq!(status(&mut g, sync), GL_SIGNALED);
    assert_eq!(client_wait_sync(&mut g, sync, 0, 0), GL_ALREADY_SIGNALED);
    assert_eq!(g.dev.calls(), calls, "no kgpu trip");
}

#[test]
fn client_wait_answers() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let kgpu = 2;
    let (sync, seqno) = fence_after_work(&mut g);
    // A zero timeout polls once and does not block.
    let calls = g.dev.calls();
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(client_wait_sync(&mut g, sync, 0, 0), GL_TIMEOUT_EXPIRED);
    assert_eq!(g.dev.log()[calls..], [Call::Wait { context: kgpu, seqno, timeout_ns: 0 }]);
    // A timeout: the poll, then the wait for that long, which runs out.
    let calls = g.dev.calls();
    g.dev.fail_next(FakeOp::Wait, ETIME);
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(client_wait_sync(&mut g, sync, 0, 1_000), GL_TIMEOUT_EXPIRED);
    assert_eq!(
        g.dev.log()[calls..],
        [Call::Wait { context: kgpu, seqno, timeout_ns: 0 }, Call::Wait { context: kgpu, seqno, timeout_ns: 1_000 }]
    );
    // Unsignaled when the call began, signaled within the timeout.
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(client_wait_sync(&mut g, sync, 0, 1_000), GL_CONDITION_SATISFIED);
    // GL's largest timeout waits as long as the kernel's signed one can.
    let (late, seqno) = fence_after_work(&mut g);
    let calls = g.dev.calls();
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(client_wait_sync(&mut g, late, 0, GL_TIMEOUT_IGNORED), GL_CONDITION_SATISFIED);
    assert_eq!(g.dev.log()[calls + 1], Call::Wait { context: kgpu, seqno, timeout_ns: i64::MAX });
    // From then on both are signaled in the model.
    let calls = g.dev.calls();
    assert_eq!(client_wait_sync(&mut g, sync, 0, 1_000), GL_ALREADY_SIGNALED);
    assert_eq!(client_wait_sync(&mut g, late, 0, 0), GL_ALREADY_SIGNALED);
    assert_eq!(g.dev.calls(), calls);
    // Signaled at the call: GL_ALREADY_SIGNALED from the poll.
    let (polled, _) = fence_after_work(&mut g);
    assert_eq!(client_wait_sync(&mut g, polled, 0, 1_000), GL_ALREADY_SIGNALED);
    // After glFinish the model knows, as dEQP's finish-before-wait cases
    // expect.
    let (finished, _) = fence_after_work(&mut g);
    finish(&mut g);
    let calls = g.dev.calls();
    assert_eq!(client_wait_sync(&mut g, finished, 0, 10), GL_ALREADY_SIGNALED);
    assert_eq!(g.dev.calls(), calls);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert!(diags().is_empty());
}

#[test]
fn the_flush_flag_submits_before_blocking() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let (sync, _) = fence_after_work(&mut g);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    let before = g.dev.log().len();
    g.dev.fail_next(FakeOp::Wait, ETIME);
    assert_eq!(client_wait_sync(&mut g, sync, GL_SYNC_FLUSH_COMMANDS_BIT, 5), GL_CONDITION_SATISFIED);
    let log = &g.dev.log()[before..];
    assert!(matches!(log, [Call::Wait { timeout_ns: 0, .. }, Call::Submit { .. }, Call::Wait { timeout_ns: 5, .. }]), "{log:?}");
    // A signaled sync needs no flush: the queued work stays queued.
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    let before = g.dev.log().len();
    assert_eq!(client_wait_sync(&mut g, sync, GL_SYNC_FLUSH_COMMANDS_BIT, 5), GL_ALREADY_SIGNALED);
    assert_eq!(g.dev.log().len(), before);
}

#[test]
fn a_zero_timeout_client_wait_never_blocks() {
    // The flag's flush may arm the submission throttle; a zero timeout
    // must not wait for it, as a zero-timeout eglClientWaitSync does not.
    let (mut g, _) = Gl::current_es3(4, 4);
    let r = egl::current().unwrap().1;
    let mut sync = 0;
    for _ in 0..cmdbuf::RECLAIM_AT + 2 {
        clear(&mut g, GL_COLOR_BUFFER_BIT);
        sync = fence_sync(&mut g, GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
    }
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    let held = g.drv.context_mut(r).unwrap().cmds.in_flight();
    assert!(held + 1 >= cmdbuf::RECLAIM_AT, "the next flush arms the throttle ({held} held)");
    g.dev.fail_next(FakeOp::Wait, ETIME);
    let before = g.dev.log().len();
    assert_eq!(client_wait_sync(&mut g, sync, GL_SYNC_FLUSH_COMMANDS_BIT, 0), GL_TIMEOUT_EXPIRED);
    let log = &g.dev.log()[before..];
    let blocking: Vec<&Call> = log.iter().filter(|c| matches!(c, Call::Wait { timeout_ns, .. } if *timeout_ns != 0)).collect();
    assert!(blocking.is_empty(), "{blocking:?}");
    assert!(log.iter().any(|c| matches!(c, Call::Submit { .. })), "it flushed");
    // The throttle stays armed: the context's next call waits for it.
    let before = g.dev.log().len();
    flush(&mut g);
    assert!(g.dev.log()[before..].iter().any(|c| matches!(c, Call::Wait { timeout_ns: -1, .. })));
}

#[test]
fn client_waits_run_without_the_driver_lock() {
    // The fake device records whether the lock was held at each wait, and
    // the hook counts its calls, so a wait made inside `locked` or around
    // the hook fails this test.
    use crate::kgpu::DRIVER_LOCK_HELD;
    struct Shared<'a>(&'a Mutex<Gl>, usize);
    impl Gpu for Shared<'_> {
        type Dev = FakeDevice;
        fn locked<R>(&mut self, f: impl FnOnce(&mut Driver, &mut FakeDevice) -> R) -> R {
            let mut g = self.0.lock().unwrap();
            let g = &mut *g;
            DRIVER_LOCK_HELD.with(|held| held.set(true));
            let out = f(&mut g.drv, &mut g.dev);
            DRIVER_LOCK_HELD.with(|held| held.set(false));
            out
        }
        fn wait(&mut self, kgpu: u32, seqno: u64) -> Result<(), i32> {
            self.0.lock().unwrap().dev.wait(kgpu, seqno, -1)
        }
        fn wait_timeout(&mut self, kgpu: u32, seqno: u64, timeout_ns: i64) -> Result<(), i32> {
            self.1 += 1;
            // Another thread can take the driver lock during the wait.
            let other = std::thread::scope(|scope| scope.spawn(|| self.0.lock().map(|_| ()).is_ok()).join().unwrap());
            assert!(other, "the driver lock is free during the wait");
            self.0.lock().unwrap().dev.wait(kgpu, seqno, timeout_ns)
        }
        fn fd_wait(&mut self, _: i32, _: i64) -> Result<(), i32> {
            unreachable!("a GL sync waits on no fd")
        }
        fn unlocked<R>(&mut self, f: impl FnOnce(&mut FakeDevice) -> R) -> R {
            f(&mut self.0.lock().unwrap().dev)
        }
    }
    let (mut g, _) = Gl::current_es3(4, 4);
    let (sync, _) = fence_after_work(&mut g);
    g.dev.fail_next(FakeOp::Wait, ETIME);
    let before = g.dev.waits_under_lock.len();
    let shared = Mutex::new(g);
    let mut gpu = Shared(&shared, 0);
    assert_eq!(client_wait_sync(&mut gpu, sync, 0, 1_000), GL_CONDITION_SATISFIED);
    assert_eq!(gpu.1, 1, "the blocking wait went through the unlocked hook");
    // The zero-timeout poll ran under the lock, which it may: it never parks.
    assert_eq!(shared.lock().unwrap().dev.waits_under_lock[before..], [true, false]);
}

#[test]
fn a_lost_context_signals_its_syncs() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let kgpu = 2;
    let (sync, _) = fence_after_work(&mut g);
    // The wait finds the context lost: the diagnostic once, and the
    // waiter is released, not hung.
    diags();
    g.dev.set_status(kgpu, EIO, crate::kgpu::KGPU_RESET_UNKNOWN);
    g.dev.fail_next(FakeOp::Wait, ETIME);
    g.dev.fail_next(FakeOp::Wait, EIO);
    assert_eq!(client_wait_sync(&mut g, sync, 0, 1_000), GL_CONDITION_SATISFIED);
    assert_eq!(diags(), ["kandelo-gl: glClientWaitSync: GPU context lost: EIO (renderer lost or device reset)\n"]);
    // The context is lost now, and every later call does nothing.
    assert_eq!(status(&mut g, sync), GL_SIGNALED);
    assert_eq!(fence_sync(&mut g, GL_SYNC_GPU_COMMANDS_COMPLETE, 0), 0);
    assert_eq!(is_sync(&mut g, sync), GL_FALSE);
}

#[test]
fn khr_robustness_answers_completion_on_a_lost_context() {
    // GL_KHR_robustness §2.3.1rob on ES 3.0: GetSynciv(SYNC_STATUS) writes
    // SIGNALED whatever its other parameters, and ClientWaitSync, which a
    // polling program could otherwise loop on, answers completion.
    const LOSE_ES3: [EGLint; 5] = [
        egl::EGL_CONTEXT_CLIENT_VERSION, 3,
        egl::EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT, egl::EGL_LOSE_CONTEXT_ON_RESET,
        egl::EGL_NONE,
    ];
    let mut g = current_with(&LOSE_ES3);
    let (sync, _) = fence_after_work(&mut g);
    g.dev.set_status(2, EIO, crate::kgpu::KGPU_RESET_INNOCENT);
    clear(&mut g, GL_COLOR_BUFFER_BIT);
    g.dev.fail_next(FakeOp::Wait, EIO);
    finish(&mut g);
    diags();
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    let calls = g.dev.calls();
    assert_eq!(synciv(&mut g, 0x1234, GL_SYNC_STATUS, 0), (None, Some(GL_SIGNALED as GLint)));
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    assert_eq!(synciv(&mut g, sync, GL_OBJECT_TYPE, 1), (None, None));
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    assert_eq!(client_wait_sync(&mut g, sync, 0, GL_TIMEOUT_IGNORED), GL_ALREADY_SIGNALED);
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    assert_eq!(fence_sync(&mut g, GL_SYNC_GPU_COMMANDS_COMPLETE, 0), 0);
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    wait_sync(&mut g, sync, 0, GL_TIMEOUT_IGNORED);
    assert_eq!(get_error(&mut g), GL_CONTEXT_LOST_KHR);
    assert_eq!(g.dev.calls(), calls, "no kgpu trip");
}

#[test]
fn negative_api_errors() {
    // dEQP-GLES3.functional.negative_api's sync cases, and the other
    // errors of §5.2 and §6.1.8.
    let (mut g, _) = Gl::current_es3(4, 4);
    assert_eq!(fence_sync(&mut g, u32::MAX, 0), 0);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert_eq!(fence_sync(&mut g, GL_SYNC_GPU_COMMANDS_COMPLETE, 0x10), 0);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    let sync = fence_sync(&mut g, GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
    wait_sync(&mut g, 0, 0, GL_TIMEOUT_IGNORED);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    wait_sync(&mut g, sync, 0x10, GL_TIMEOUT_IGNORED);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    wait_sync(&mut g, sync, 0, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // A valid server wait makes no kgpu trip and queues nothing.
    let calls = g.dev.calls();
    wait_sync(&mut g, sync, 0, GL_TIMEOUT_IGNORED);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    assert_eq!(g.dev.calls(), calls);
    assert_eq!(client_wait_sync(&mut g, 0, 0, 10_000), GL_WAIT_FAILED);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(client_wait_sync(&mut g, sync, 4, 10_000), GL_WAIT_FAILED);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    delete_sync(&mut g, 1);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    delete_sync(&mut g, 0);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // glGetSynciv writes nothing on an error.
    assert_eq!(synciv(&mut g, 0, GL_OBJECT_TYPE, 32), (None, None));
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(synciv(&mut g, sync, u32::MAX, 32), (None, None));
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
    assert_eq!(synciv(&mut g, sync, GL_SYNC_STATUS, -1), (None, None));
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(is_sync(&mut g, 0), GL_FALSE);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
    // A deleted name is no sync object.
    delete_sync(&mut g, sync);
    assert_eq!(is_sync(&mut g, sync), GL_FALSE);
    delete_sync(&mut g, sync);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert_eq!(client_wait_sync(&mut g, sync, 0, 0), GL_WAIT_FAILED);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    assert!(diags().is_empty());
}

#[test]
fn a_sync_handle_names_no_egl_object_and_no_other_context_sync() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let sync = fence_sync(&mut g, GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
    let egl_sync = g.drv.create_sync(&mut g.dev, DISPLAY, egl::EGL_SYNC_FENCE as u32, &[]);
    assert_ne!(egl_sync, 0);
    assert_ne!(egl_sync, sync);
    let mut value = 0;
    assert_eq!(g.drv.get_sync_attrib(&mut g.dev, DISPLAY, sync, egl::EGL_SYNC_STATUS, Some(&mut value)), 0);
    assert_eq!(egl::thread::get_error(), egl::EGL_BAD_PARAMETER);
    assert_eq!(is_sync(&mut g, egl_sync), GL_FALSE);
    delete_sync(&mut g, egl_sync);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
    // Another context is its own share group (share contexts are
    // refused): it does not see the first one's sync.
    let config = g.config();
    let other = g.drv.create_context(&mut g.dev, DISPLAY, config, egl::NO_HANDLE, &super::tests::ES3);
    let surface = g.pbuffer(4, 4);
    assert_eq!(g.make_current(surface, other), 1);
    assert_eq!(is_sync(&mut g, sync), GL_FALSE);
    assert_eq!(client_wait_sync(&mut g, sync, 0, 0), GL_WAIT_FAILED);
    assert_eq!(get_error(&mut g), GL_INVALID_VALUE);
}

#[test]
fn an_es2_context_has_no_sync_calls() {
    let (mut g, _) = Gl::current_pbuffer(4, 4);
    let calls = g.dev.calls();
    assert_eq!(fence_sync(&mut g, GL_SYNC_GPU_COMMANDS_COMPLETE, 0), 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(is_sync(&mut g, 4), GL_FALSE);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    delete_sync(&mut g, 0);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(client_wait_sync(&mut g, 4, 0, 0), GL_WAIT_FAILED);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    wait_sync(&mut g, 4, 0, GL_TIMEOUT_IGNORED);
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(synciv(&mut g, 4, GL_SYNC_STATUS, 1), (None, None));
    assert_eq!(get_error(&mut g), GL_INVALID_OPERATION);
    assert_eq!(g.dev.calls(), calls);
    // Nor the limit.
    assert_eq!(get(&mut g, GL_MAX_SERVER_WAIT_TIMEOUT), None);
    assert_eq!(get_error(&mut g), GL_INVALID_ENUM);
}

#[test]
fn max_server_wait_timeout_is_modeled() {
    let (mut g, _) = Gl::current_es3(4, 4);
    let value = get_es3(&mut g, GL_MAX_SERVER_WAIT_TIMEOUT).expect("an ES 3.0 limit");
    let (values, n) = value.integers64();
    assert_eq!(values[..n], [i64::from(MAX_SERVER_WAIT_TIMEOUT)]);
    assert_eq!(get_error(&mut g), GL_NO_ERROR);
}

#[test]
fn the_sync_calls_are_exported_and_not_stubs() {
    for name in ["glFenceSync", "glIsSync", "glDeleteSync", "glClientWaitSync", "glWaitSync", "glGetSynciv"] {
        assert!(egl::get_proc_address(name.as_bytes()).is_some(), "{name}");
        assert!(egl::exported_names().contains(&name), "{name}");
        assert!(!stubs::ES3_STUB_NAMES.contains(&name), "{name}");
    }
}
