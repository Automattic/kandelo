// The life of the GPU worker, with the host as a list of the orders it got.

use wasm_posix_shared::device_notice_wire::{self as notice, GpuState};
use wasm_posix_shared::kgpu_host::GpuWorkerState;

const MILLI: u64 = 1_000_000;

#[derive(Debug, PartialEq, Eq)]
enum Order {
    Start(u32),
    Stop(u32),
    Told(GpuState, u32),
}
use GpuState::{DownAtLimit, DownTimedOut, Restarting, Up};
use Order::{Start, Stop, Told};

/// A device whose host runs an executor that renders, before its first record.
fn hosted() -> Fixture<impl HostIO> {
    let mut f = grouped();
    let (device, groups) = f.table.kgpu_parts();
    device.attach(groups, true, true);
    orders();
    f
}

fn orders() -> Vec<Order> {
    let state = |status| *[Up, Restarting, DownAtLimit, DownTimedOut].iter().find(|s| **s as i32 == status).unwrap();
    crate::device_notice::take(usize::MAX).into_iter().map(|n| match (n.kind, n.status) {
        (notice::KIND_GPU_WORKER, notice::GPU_WORKER_START) => Start(n.id),
        (notice::KIND_GPU_WORKER, notice::GPU_WORKER_STOP) => Stop(n.id),
        (notice::KIND_GPU_STATE, status) => Told(state(status), n.id),
        _ => panic!("an unexpected notice {n:?}"),
    }).collect()
}

impl<H: HostIO> Fixture<H> {
    fn ready(&mut self, generation: u32, now: u64) {
        self.table.kgpu_worker_event(&mut self.host, generation, true, now);
    }

    fn gone(&mut self, generation: u32, now: u64) {
        self.table.kgpu_worker_event(&mut self.host, generation, false, now);
    }

    fn expire(&mut self, now: u64) {
        self.table.kgpu_expire(&mut self.host, now);
    }

    fn deadline(&mut self) -> Option<u64> {
        self.table.kgpu_deadline()
    }

    /// The first worker of the device, serving.
    fn first_worker(&mut self) -> u32 {
        let context = self.create();
        self.table.kgpu_settle(&self.host);
        self.table.kgpu_kick_if_filled(&self.host, true);
        assert_eq!(orders(), [Start(1)]);
        self.ready(1, 0);
        context
    }

    fn backing(&mut self, backing: Option<u64>, now: u64) {
        let (device, groups) = self.table.kgpu_parts();
        device.follow_backing(groups, backing, now);
    }
}

#[test]
fn the_first_record_starts_one_worker() {
    let mut f = hosted();
    assert_eq!(f.table.kgpu_state(), GpuWorkerState::Idle);
    assert_eq!(f.deadline(), None);
    f.first_worker();
    assert_eq!(f.table.kgpu_state(), GpuWorkerState::Running);
    assert!(f.table.kgpu_is_worker(1));
    assert!(!f.table.kgpu_is_worker(0) && !f.table.kgpu_is_worker(2));
    f.drain();
    f.create();
    f.table.kgpu_kick_if_filled(&f.host, true);
    assert_eq!(orders(), [], "a running worker is only kicked");
}

#[test]
fn a_dead_worker_is_replaced_after_the_delay() {
    let mut f = hosted();
    let old = f.first_worker();
    f.gone(1, SECOND);
    assert_eq!(orders(), [Told(Restarting, 1)]);
    assert_eq!(f.table.kgpu_state(), GpuWorkerState::Down);
    assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
    assert_eq!(f.deadline(), Some(SECOND + 100 * MILLI));
    f.expire(SECOND + 99 * MILLI);
    assert_eq!(orders(), []);
    f.expire(SECOND + 100 * MILLI);
    assert_eq!(orders(), [Start(2)]);
    // Words of the dead worker change nothing.
    f.ready(1, 2 * SECOND);
    f.gone(1, 2 * SECOND);
    assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
    f.ready(2, 2 * SECOND);
    assert_eq!(orders(), [Told(Up, 1)]);
    assert_eq!(f.submit(old, 0).0, Err(Errno::EIO));
    f.create();
}

#[test]
fn a_restored_machine_gets_a_new_worker_at_once_and_counts_no_fault() {
    let mut f = hosted();
    let old = f.first_worker();
    f.table.kgpu_restored(&f.host, SECOND);
    assert_eq!(orders(), [Start(2)]);
    assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
    // Words of the worker of the frozen host change nothing.
    f.gone(1, SECOND);
    assert_eq!(orders(), []);
    f.ready(2, SECOND);
    assert_eq!(orders(), [], "the embedder was told of no fault");
    assert_eq!(f.submit(old, 0).0, Ok(ParkOutcome::Done(0)));
    f.create();
    f.gone(2, 2 * SECOND);
    assert_eq!(orders(), [Told(Restarting, 1)]);
    assert_eq!(f.submit(old, 0).0, Err(Errno::EIO), "a reset keeps no context");
}

#[test]
fn a_restored_machine_keeps_its_contexts_for_the_new_executor() {
    let mut f = hosted();
    let kept = f.first_worker();
    let busy = f.create();
    let gone = f.create();
    f.drain();
    f.submit(busy, 0).0.unwrap();
    f.table.kgpu_restored(&f.host, SECOND);
    assert_eq!(f.status(kept), Ok((0, abi::KGPU_RESET_NONE)));
    assert_eq!(f.submit(kept, 0).0, Err(Errno::EAGAIN), "it waits for the new executor");
    assert_eq!(f.status(busy), Ok((EIO, abi::KGPU_RESET_UNKNOWN)), "its work in flight is gone");
    assert_eq!(f.request(DESTROY, &mut destroy_arg(gone)), Ok(ParkOutcome::Done(0)));
    f.ready(2, SECOND);
    assert_eq!(records(&f.drain()), [(SubmissionKind::ContextRestore, kept, 0)]);
    assert_eq!(f.submit(kept, 0).0, Ok(ParkOutcome::Done(0)));
    // The executor could not make it again.
    f.lose_with(kept, EIO);
    assert_eq!(f.status(kept), Ok((EIO, abi::KGPU_RESET_UNKNOWN)));
}

#[test]
fn a_kept_context_is_lost_when_no_executor_comes() {
    let mut f = hosted();
    let kept = f.first_worker();
    f.drain();
    f.table.kgpu_restored(&f.host, SECOND);
    orders();
    f.expire(SECOND + RESTART_SERVE_TIMEOUT_NS);
    assert_eq!(orders(), [Told(DownTimedOut, 0), Stop(2)]);
    assert_eq!(f.status(kept), Ok((EIO, abi::KGPU_RESET_UNKNOWN)));
    assert_eq!(f.submit(kept, 0).0, Err(Errno::EIO));
}

#[test]
fn a_restored_machine_without_a_worker_starts_none() {
    let mut f = hosted();
    f.table.kgpu_restored(&f.host, SECOND);
    assert_eq!(orders(), []);
    assert_eq!(f.table.kgpu_state(), GpuWorkerState::Idle);
    f.first_worker();
}

#[test]
fn a_restored_machine_keeps_a_device_that_is_down_at_the_limit() {
    let mut f = hosted();
    f.first_worker();
    for generation in 1..=3 {
        let at = u64::from(generation) * SECOND;
        f.gone(generation, at);
        f.expire(at + 100 * MILLI);
        f.ready(generation + 1, at + 200 * MILLI);
    }
    f.gone(4, 4 * SECOND);
    orders();
    let (device, groups) = f.table.kgpu_parts();
    device.attach(groups, true, true);
    f.table.kgpu_restored(&f.host, 5 * SECOND);
    assert_eq!(orders(), []);
    assert_eq!(f.table.kgpu_state(), GpuWorkerState::Down);
    assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::ENODEV));
}

#[test]
fn a_crash_loop_ends_until_the_embedder_restarts_the_device() {
    let mut f = hosted();
    f.first_worker();
    for generation in 1..=3 {
        let at = u64::from(generation) * SECOND;
        f.gone(generation, at);
        f.expire(at + 100 * MILLI);
        assert_eq!(orders(), [Told(Restarting, generation), Start(generation + 1)]);
        f.ready(generation + 1, at + 200 * MILLI);
        assert_eq!(orders(), [Told(Up, generation)]);
    }
    f.gone(4, 4 * SECOND);
    assert_eq!(orders(), [Told(DownAtLimit, 4)]);
    assert_eq!(f.deadline(), None, "nothing more is due");
    assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::ENODEV));

    assert!(f.table.kgpu_restart(&f.host, 9 * SECOND));
    assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN), "one is on its way");
    f.expire(9 * SECOND);
    assert_eq!(orders(), [Start(5)]);
    f.ready(5, 10 * SECOND);
    assert_eq!(orders(), [Told(Up, 4)]);
    assert!(!f.table.kgpu_restart(&f.host, 10 * SECOND), "it serves");
    f.create();
}

#[test]
fn a_restart_asked_for_while_a_worker_stops_comes_after_it() {
    let mut f = hosted();
    f.first_worker();
    let (_, _) = { let c = f.create(); f.submit(c, 0) };
    f.drain_at(0);
    f.expire(T);
    f.expire(T + GPU_HANG_GRACE_NS);
    assert_eq!(orders(), [Stop(1)]);
    assert!(f.table.kgpu_restart(&f.host, T + 2 * SECOND));
    assert_eq!(orders(), []);
    f.gone(1, T + 3 * SECOND);
    f.expire(T + 3 * SECOND);
    assert_eq!(orders(), [Told(Restarting, 1), Start(2)], "at once, not after the delay");
}

#[test]
fn a_restart_that_does_not_serve_in_time_takes_the_device_down() {
    let mut f = hosted();
    f.first_worker();
    f.gone(1, 0);
    f.expire(100 * MILLI);
    orders();
    wake_events();
    assert_eq!(f.deadline(), Some(RESTART_SERVE_TIMEOUT_NS));
    f.expire(RESTART_SERVE_TIMEOUT_NS - 1);
    assert_eq!((orders(), wake_events()), (vec![], 0));
    assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
    f.expire(RESTART_SERVE_TIMEOUT_NS);
    assert_eq!(orders(), [Told(DownTimedOut, 1), Stop(2)]);
    assert!(wake_events() != 0, "the parked create re-executes");
    assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::ENODEV));
    // It serves too late, and its end is no second fault.
    f.ready(2, RESTART_SERVE_TIMEOUT_NS + 1);
    f.gone(2, RESTART_SERVE_TIMEOUT_NS + 2);
    assert_eq!(orders(), []);
    assert_eq!(f.deadline(), None);
    assert!(f.table.kgpu_restart(&f.host, 20 * SECOND));
    f.expire(20 * SECOND);
    f.ready(3, 21 * SECOND);
    assert_eq!(orders(), [Start(3), Told(Up, 1)]);
    f.create();
}

#[test]
fn a_stalled_host_gives_the_restart_its_time_again() {
    let mut f = hosted();
    f.first_worker();
    f.gone(1, 0);
    f.expire(100 * MILLI);
    orders();
    let late = RESTART_SERVE_TIMEOUT_NS + WATCHDOG_STALL_SLACK_NS + 1;
    f.expire(late);
    assert_eq!(orders(), []);
    assert_eq!(f.deadline(), Some(late + RESTART_SERVE_TIMEOUT_NS));
    f.expire(late + RESTART_SERVE_TIMEOUT_NS);
    assert_eq!(orders(), [Told(DownTimedOut, 1), Stop(2)]);
}

#[test]
fn a_hang_is_judged_after_the_host_was_asked_for_unread_completions() {
    use crate::group_test_host::take_kgpu_kicks;
    let mut f = hosted();
    let context = f.first_worker();
    let (_, first) = f.submit(context, 0);
    let (_, _) = f.submit(context, 0);
    assert_eq!(f.deadline(), None, "queued work is not the worker's yet");
    f.drain_at(1_000);
    assert_eq!(f.deadline(), Some(1_000 + T));
    take_kgpu_kicks();
    f.expire(1_000 + T);
    assert_eq!((take_kgpu_kicks(), orders()), (1, vec![]));
    // The ring held a completion: progress, so no hang.
    retire_at(&mut f, context, first, 1_000 + T + 1);
    assert_eq!(f.deadline(), Some(1_000 + T + 1 + T));
    let due = 1_001 + 2 * T;
    f.expire(due);
    assert_eq!(f.deadline(), Some(due + GPU_HANG_GRACE_NS));
    f.expire(due + GPU_HANG_GRACE_NS);
    assert_eq!(orders(), [Stop(1)]);
    assert_eq!(f.table.kgpu_state(), GpuWorkerState::Resetting);
    assert_eq!(f.deadline(), None, "reported once");
    f.gone(1, due + 2 * GPU_HANG_GRACE_NS);
    assert_eq!(orders(), [Told(Restarting, 1)]);
}

#[test]
fn a_malformed_batch_stops_the_worker() {
    let mut f = hosted();
    f.first_worker();
    assert_eq!(f.table.kgpu_complete(&mut f.host, &[0; 3]), Err(Errno::EINVAL));
    assert_eq!(orders(), [Stop(1)]);
}

#[test]
fn a_worker_ends_with_its_backing_and_the_next_waits_for_one() {
    let mut f = hosted();
    f.first_worker();
    let backing = f.table.kgpu_backing();
    f.backing(None, SECOND);
    assert_eq!(orders(), [Stop(1)]);
    assert_eq!(f.request(CREATE, &mut create_arg()), Err(Errno::EAGAIN));
    let (device, groups) = f.table.kgpu_parts();
    device.worker_event(groups, 1, false, 2 * SECOND);
    assert_eq!(orders(), [], "no fault");
    assert_eq!(f.table.kgpu_state(), GpuWorkerState::Parked);
    assert_eq!(f.deadline(), None);
    assert!(!f.table.kgpu_restart(&f.host, 3 * SECOND), "there is nothing to restart");
    f.backing(backing, 4 * SECOND);
    f.expire(4 * SECOND);
    assert_eq!(orders(), [Start(2)]);

    // The next backing appears while the worker of the last one stops.
    f.ready(2, 5 * SECOND);
    f.backing(None, 6 * SECOND);
    f.backing(backing, 6 * SECOND);
    assert_eq!(orders(), [Stop(2)]);
    f.expire(7 * SECOND);
    assert_eq!(orders(), []);
    f.gone(2, 8 * SECOND);
    f.expire(8 * SECOND);
    assert_eq!(orders(), [Start(3)]);
}

/// Programs that exit within milliseconds end their group while its worker is
/// still starting, and the next group can have its backing before the host
/// reports that worker gone. The fourth in a minute once kept the device down.
#[test]
fn groups_that_end_before_their_worker_serves_are_not_faults() {
    let mut f = hosted();
    f.first_worker();
    let groups = 2 * RESTART_LIMIT as u32;
    for generation in 1..=groups {
        let at = u64::from(generation) * SECOND;
        f.backing(None, at);
        f.backing(Some(at), at);
        assert_eq!(orders(), [Stop(generation)]);
        f.gone(generation, at);
        f.expire(at);
        assert_eq!(orders(), [Start(generation + 1)], "at once, and nothing is told");
    }
    // The next worker fails by itself: that is a fault, the first one.
    for fault in 1..=RESTART_LIMIT as u32 {
        let at = 20 * SECOND + u64::from(fault) * SECOND;
        f.gone(groups + fault, at);
        f.expire(at + 100 * MILLI);
        assert_eq!(orders(), [Told(Restarting, fault), Start(groups + fault + 1)]);
    }
    f.gone(groups + RESTART_LIMIT as u32 + 1, 30 * SECOND);
    assert_eq!(orders(), [Told(DownAtLimit, RESTART_LIMIT as u32 + 1)]);
}

#[test]
fn a_backing_that_ends_during_a_restart_ends_the_reported_fault() {
    let mut f = hosted();
    f.first_worker();
    let backing = f.table.kgpu_backing();
    f.gone(1, 0);
    assert_eq!(orders(), [Told(Restarting, 1)]);
    f.backing(None, MILLI);
    assert_eq!(orders(), [Told(Up, 1)]);
    f.expire(SECOND);
    assert_eq!(orders(), []);
    // Also when the restarted worker is already on its way.
    f.backing(backing, 2 * SECOND);
    f.expire(2 * SECOND);
    assert_eq!(orders(), [Start(2)]);
    f.backing(None, 3 * SECOND);
    f.backing(backing, 3 * SECOND);
    assert_eq!(orders(), [Stop(2)]);
    f.gone(2, 4 * SECOND);
    f.expire(4 * SECOND);
    assert_eq!(orders(), [Start(3)]);
}

#[test]
fn a_device_kept_down_is_restarted_for_the_next_group() {
    let mut f = hosted();
    f.first_worker();
    let backing = f.table.kgpu_backing();
    for generation in 1..=4 {
        f.gone(generation, u64::from(generation) * SECOND);
        f.expire(u64::from(generation) * SECOND + 100 * MILLI);
    }
    assert_eq!(orders().last(), Some(&Told(DownAtLimit, 4)));
    f.backing(None, 5 * SECOND);
    f.backing(backing, 5 * SECOND);
    assert_eq!((orders(), f.table.kgpu_state()), (vec![], GpuWorkerState::Down), "still down");
    f.backing(None, 5 * SECOND);
    assert!(!f.table.kgpu_restart(&f.host, 6 * SECOND), "no worker comes until a group has the GPU");
    assert_eq!((orders(), f.table.kgpu_state()), (vec![Told(Up, 4)], GpuWorkerState::Parked));
    f.backing(backing, 7 * SECOND);
    f.expire(7 * SECOND);
    assert_eq!(orders(), [Start(5)]);
}

#[test]
fn a_record_without_a_group_parks_the_device() {
    let mut table = ProcessTable::new();
    let (device, groups) = table.kgpu_parts();
    device.attach(groups, true, true);
    device.start_for_work(groups, 0);
    assert_eq!(table.kgpu_state(), GpuWorkerState::Parked);
    assert_eq!(orders(), []);
}

#[test]
fn a_device_that_is_down_keeps_the_displays_time() {
    const PERIOD: u64 = 1_000_000_000 / 60;
    let (_g, mut d) = machine();
    let (device, groups) = d.f.table.kgpu_parts();
    device.attach(groups, false, true);
    orders();
    assert_eq!(d.f.request(CREATE, &mut create_arg()), Err(Errno::ENODEV));
    assert_eq!(d.f.deadline(), None, "a dark display needs no time");
    let fb = d.dumb_fb();
    d.modeset(fb);
    d.f.table.kgpu_queue_noted_display(&d.f.host);
    assert_eq!(orders(), [], "nothing can run a worker");
    let start = 5 * SECOND;
    d.f.expire(start);
    assert_eq!(d.f.deadline(), Some(start + PERIOD));

    let before = crate::dri::vblank_count();
    d.flip(fb).unwrap();
    d.f.expire(start + PERIOD - 1);
    assert_eq!(d.flip_events(), 0);
    d.f.expire(start + PERIOD);
    assert_eq!((d.flip_events(), crate::dri::vblank_count()), (1, before + 1));
    // A late timer keeps the rate, and a stall is not caught up on.
    d.f.expire(start + 2 * PERIOD + PERIOD / 4);
    assert_eq!(d.f.deadline(), Some(start + 3 * PERIOD));
    d.f.expire(start + 9 * PERIOD);
    assert_eq!(d.f.deadline(), Some(start + 10 * PERIOD));
    assert_eq!(crate::dri::vblank_count(), before + 3);
}

#[test]
fn the_worker_keeps_the_time_once_it_serves() {
    let (_g, mut d) = machine();
    let (device, groups) = d.f.table.kgpu_parts();
    device.attach(groups, true, true);
    let fb = d.dumb_fb();
    d.modeset(fb);
    d.f.table.kgpu_queue_noted_display(&d.f.host);
    assert_eq!(orders(), [Start(1)]);
    d.f.ready(1, 0);
    assert_eq!(d.f.deadline(), None);
    d.f.gone(1, SECOND);
    d.f.expire(SECOND);
    assert!(d.f.deadline().is_some_and(|due| due < SECOND + 100 * MILLI), "vblanks, before the restart");
    d.f.expire(SECOND + 100 * MILLI);
    orders();
    crate::group_test_host::take_kgpu_kicks();
    d.f.ready(2, SECOND + 110 * MILLI);
    assert_eq!(crate::group_test_host::take_kgpu_kicks(), 1, "the host is told of the replayed state");
    d.f.drain_at(2 * SECOND);
    assert_eq!(d.f.deadline(), None);
}
