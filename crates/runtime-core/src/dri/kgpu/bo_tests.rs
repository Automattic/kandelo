// kgpu BOs in the kernel (Rust GPU slice 5 ruling G9): their device
// records, BO entries in submissions, their lifetime while work is in
// flight (review focus 5), their implicit fences (G8) and the restart
// replay (G6).

use super::*;
use crate::dri::fence::{SwTimeline, Timeline, Usage};
use crate::dri::kgpu::DisplayGuard;
use wasm_posix_shared::dri::*;
use wasm_posix_shared::flags::O_RDWR;

/// The BO registry and the KMS device are process-global under test; each
/// test holds both, and starts with no KMS state (the device's vblank
/// clock follows the CRTC, Task 8a review M4).
struct Locked {
    _display: DisplayGuard,
    _registry: std::sync::MutexGuard<'static, ()>,
    _master: std::sync::MutexGuard<'static, ()>,
}

fn display() -> Locked {
    let master = crate::dri::master::lock_for_test();
    crate::dri::kms::reset_for_test();
    let registry = crate::dri::bo::TEST_REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::dri::bo::reset_registry();
    Locked { _display: DisplayGuard::on(), _registry: registry, _master: master }
}

fn ioctl<H: HostIO>(f: &mut Fixture<H>, fd: i32, request: u32, buf: &mut [u8]) -> Result<(), Errno> {
    let proc = f.table.get_mut(f.pid).unwrap();
    crate::syscalls::sys_ioctl_local(proc, &mut f.host, fd, request, buf, &mut Default::default())
}

/// A descriptor of a new open file, with `dri` as its DRI sidecar (the
/// fixture's storage host serves no path lookups, so the render node is
/// installed as `sys_open` installs it).
fn install<H: HostIO>(f: &mut Fixture<H>, dri: Option<crate::ofd::DriOfdState>) -> i32 {
    let proc = f.table.get_mut(f.pid).unwrap();
    let ofd = proc.ofd_table.create(crate::ofd::FileType::CharDevice, O_RDWR, -8, b"/dev/dri/renderD128".to_vec());
    proc.ofd_table.get_mut(ofd).unwrap().dri_state = dri.map(crate::IoBox::new);
    proc.fd_table.alloc(crate::fd::OpenFileDescRef(ofd), 0).unwrap()
}

fn open_drm<H: HostIO>(f: &mut Fixture<H>) -> i32 {
    install(f, Some(crate::ofd::DriOfdState::RenderNode(crate::ofd::DriFdState::default())))
}

/// A 4x4 kgpu BO of `format` on DRM file `fd`: (GEM handle, BoId).
fn gpu_bo<H: HostIO>(f: &mut Fixture<H>, fd: i32, format: u32) -> (u32, BoId) {
    let mut buf = [0u8; 16];
    for (i, v) in [4u32, 4, format, 5].into_iter().enumerate() {
        buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    ioctl(f, fd, DRM_IOCTL_WPK_CREATE_GPU_BO, &mut buf).unwrap();
    let handle = u32_at(&buf, 8);
    let proc = f.table.get(f.pid).unwrap();
    let index = proc.fd_table.get(fd).unwrap().ofd_ref.0;
    let bo = *proc.ofd_table.get(index).unwrap().dri().unwrap().gem.borrow().handles.get(&handle).unwrap();
    (handle, bo)
}

fn gem_close<H: HostIO>(f: &mut Fixture<H>, fd: i32, handle: u32) {
    let mut buf = [0u8; 8];
    buf[..4].copy_from_slice(&handle.to_le_bytes());
    ioctl(f, fd, DRM_IOCTL_GEM_CLOSE, &mut buf).unwrap();
}

fn prime_fd<H: HostIO>(f: &mut Fixture<H>, fd: i32, handle: u32) -> i32 {
    let mut buf = [0u8; 12];
    buf[..4].copy_from_slice(&handle.to_le_bytes());
    buf[8..12].copy_from_slice(&(-1i32).to_le_bytes());
    ioctl(f, fd, DRM_IOCTL_PRIME_HANDLE_TO_FD, &mut buf).unwrap();
    u32_at(&buf, 8) as i32
}

fn bo_entry(access: u32, fd: i32, handle: u32) -> abi::KgpuBufferV2 {
    abi::KgpuBufferV2 { addr: 0, len: 0, access: access | abi::KGPU_ACCESS_BO, fd, handle }
}

/// One v2 submission of the fixture's stream with `entries`.
fn submit_v2<H: HostIO>(f: &mut Fixture<H>, context: u32, entries: &[abi::KgpuBufferV2])
    -> (Result<ParkOutcome, Errno>, u64) {
    f.write_buffers(entries);
    let mut arg = submit_arg(context, 16, entries.len() as u32);
    let result = f.request(SUBMIT, &mut arg);
    (result, u64_at(&arg, 32))
}

/// A drained record, decoded: kind, payload, and each buffer's (access,
/// bo, extent count).
type Decoded = (SubmissionKind, Vec<u8>, Vec<(u32, u32, u32)>);

fn decoded(bytes: &[u8]) -> Vec<Decoded> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let view = decode_submission(&bytes[at..]).unwrap();
        let buffers = (0..view.buffer_count())
            .map(|i| view.buffer(i).map(|b| (b.access, b.bo, b.extent_count())).unwrap())
            .collect();
        out.push((view.header.kind, view.payload().to_vec(), buffers));
        at += view.encoded_len;
    }
    out
}

fn create_payload(bo: BoId, fourcc: u32) -> Vec<u8> {
    abi::BoCreatePayload { bo, width: 4, height: 4, fourcc }.encode().to_vec()
}

fn destroy_payload(bo: BoId) -> Vec<u8> {
    abi::BoDestroyPayload { bo, pad: 0 }.encode().to_vec()
}

fn kinds(records: &[Decoded]) -> Vec<SubmissionKind> {
    records.iter().map(|r| r.0).collect()
}

fn fences_of(bo: BoId, write: bool) -> Vec<Fence> {
    crate::dri::with_registry(|r| r.get_mut(bo).unwrap().reservation.wait_set(write))
}

#[test]
fn gpu_bo_queues_its_bo_create_at_the_next_entry() {
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (_, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_XRGB8888);
    f.table.kgpu_settle(&f.host);
    let records = decoded(&f.drain());
    assert_eq!(records, vec![(SubmissionKind::BoCreate, create_payload(bo, DRM_FORMAT_XRGB8888), vec![])]);
    // The executor answers it at once with a Retired naming no submission,
    // which the kernel accepts and which changes nothing.
    let context = f.create();
    f.complete(CompletionKind::Retired, 0, 0).unwrap();
    assert_eq!(f.table.kgpu_parts().0.contexts.get(context).map(|c| (c.lost, c.last_retired)), Some((false, 0)));
}

#[test]
fn bo_entry_resolves_handle_and_prime_fd() {
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (handle, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let (other_handle, other) = gpu_bo(&mut f, fd, DRM_FORMAT_ABGR8888);
    let prime = prime_fd(&mut f, fd, other_handle);
    let context = f.create();
    f.drain();
    let (result, _) = submit_v2(&mut f, context, &[
        bo_entry(abi::KGPU_ACCESS_WRITE, fd, handle),
        bo_entry(abi::KGPU_ACCESS_READ, prime, 0),
    ]);
    assert_eq!(result, Ok(ParkOutcome::Done(0)));
    let records = decoded(&f.drain());
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].0, SubmissionKind::Submit);
    // A kgpu BO is named by its kernel BoId, with no extents.
    assert_eq!(records[0].2, vec![
        (abi::KGPU_ACCESS_WRITE | abi::KGPU_ACCESS_BO, bo, 0),
        (abi::KGPU_ACCESS_READ | abi::KGPU_ACCESS_BO, other, 0),
    ]);
    // A BO entry must say how it is used, and name no memory.
    for bad in [
        bo_entry(0, fd, handle),
        abi::KgpuBufferV2 { addr: u64::from(DATA), ..bo_entry(abi::KGPU_ACCESS_READ, fd, handle) },
        abi::KgpuBufferV2 { len: 4, ..bo_entry(abi::KGPU_ACCESS_READ, fd, handle) },
        // A PRIME file names its BO itself.
        bo_entry(abi::KGPU_ACCESS_READ, prime, 1),
    ] {
        assert_eq!(submit_v2(&mut f, context, &[bad]).0, Err(Errno::EINVAL), "{bad:?}");
    }
    assert!(f.drain().is_empty());
}

#[test]
fn bo_entry_of_unowned_handle_is_enoent() {
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (handle, _) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let prime = prime_fd(&mut f, fd, handle);
    let context = f.create();
    f.drain();
    // A handle this file does not hold.
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle + 7)]).0,
        Err(Errno::ENOENT));
    // A descriptor that is neither a DRM nor a PRIME file, and one that is
    // not open.
    let pipe = install(&mut f, None);
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, pipe, 0)]).0, Err(Errno::EBADF));
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, 999, 0)]).0, Err(Errno::EBADF));
    // A PRIME file still names its BO after the handle is closed.
    gem_close(&mut f, fd, handle);
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, prime, 0)]).0,
        Ok(ParkOutcome::Done(0)));
    assert_eq!(f.pinned(), 1, "the stream is pinned");
}

#[test]
fn cpu_bo_without_group_storage_is_einval() {
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    // A dumb BO under handle 9 (the storage host backs no CREATE_DUMB).
    let bo = crate::dri::with_registry(|r| r.try_alloc(4, 4, 32).map(|bo| bo.id)).unwrap();
    let handle = 9;
    {
        let proc = f.table.get(f.pid).unwrap();
        let index = proc.fd_table.get(fd).unwrap().ofd_ref.0;
        proc.ofd_table.get(index).unwrap().dri().unwrap().gem.borrow_mut().handles.insert(handle, bo);
    }
    let context = f.create();
    f.drain();
    // Never mapped into the group: the executor has no way to reach it.
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]).0, Err(Errno::EINVAL));
    assert!(f.drain().is_empty());
    assert_eq!(f.pinned(), 0);
}

#[test]
fn bo_held_until_submission_retires() {
    // Review focus 5: GEM_CLOSE, and the file closing at exit, while a
    // submission that lists the BO is in flight.
    for exit in [false, true] {
        let _g = display();
        let mut f = grouped();
        let fd = open_drm(&mut f);
        let (handle, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
        let context = f.create();
        f.drain();
        let (result, seqno) = submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_WRITE, fd, handle)]);
        assert_eq!(result, Ok(ParkOutcome::Done(0)));
        f.drain();
        if exit {
            let proc = f.table.get_mut(f.pid).unwrap();
            crate::syscalls::sys_close(proc, &mut f.host, fd).unwrap();
            assert!(f.table.get_mut(f.pid).unwrap().record_normal_exit(0));
        } else {
            gem_close(&mut f, fd, handle);
        }
        f.table.kgpu_settle(&f.host);
        let before = decoded(&f.drain());
        assert!(!kinds(&before).contains(&SubmissionKind::BoDestroy), "exit {exit}: the work still uses it");
        assert!(crate::dri::with_registry(|r| r.get(bo).is_some()));
        f.complete(CompletionKind::Retired, context, seqno).unwrap();
        // The destroy follows the retirement, as the last record naming it.
        assert_eq!(decoded(&f.drain()), vec![(SubmissionKind::BoDestroy, destroy_payload(bo), vec![])], "exit {exit}");
        assert!(crate::dri::with_registry(|r| r.get(bo).is_none()));
    }
}

#[test]
fn write_entry_sets_exclusive_kgpu_fence() {
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (handle, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let context = f.create();
    f.drain();
    let (_, write) = submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_WRITE, fd, handle)]);
    let writers = fences_of(bo, false);
    assert_eq!(writers.len(), 1);
    assert!(writers[0].ring_ordered_for_kgpu());
    assert_eq!((writers[0].seqno(), writers[0].driver_name()), (write, "kgpu"));
    let (_, read) = submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]);
    // The reader joins; the writer stays the only fence a read waits for.
    assert_eq!(fences_of(bo, false).len(), 1);
    let all = fences_of(bo, true);
    assert!(all.iter().any(|fence| fence.seqno() == read));
    f.drain();
    f.complete(CompletionKind::Retired, context, read).unwrap();
    assert!(writers[0].is_signaled(), "retirement signals the BO's fences");
    assert!(fences_of(bo, true).is_empty());
}

#[test]
fn foreign_writer_fence_parks_submit() {
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (handle, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let context = f.create();
    f.drain();
    let mut timeline = SwTimeline::new("sw_sync", Timeline::Static("foreign"));
    let writer = timeline.create_fence(1, 0);
    crate::dri::with_registry(|r| r.get_mut(bo).unwrap().reservation.add(&writer, Usage::Write));
    let next = f.table.kgpu_parts().0.next_seqno;
    // A read waits for the foreign writer: nothing commits, the task is
    // parked interruptibly (Task 6 review I2), and the fence is armed to
    // wake it.
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]).0, Err(Errno::EAGAIN));
    assert!(writer.signaling_enabled());
    assert!(f.drain().is_empty());
    assert_eq!((f.pinned(), f.table.kgpu_parts().0.next_seqno), (0, next));
    // Only the submitting thread is parked: the device, its outbox and
    // every other submission go on.
    let (other, _) = submit_v2(&mut f, context, &[]);
    assert_eq!(other, Ok(ParkOutcome::Done(0)));
    assert_eq!(kinds(&decoded(&f.drain())), vec![SubmissionKind::Submit]);
    // The host re-executes the parked request once the fence signals.
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]).0, Err(Errno::EAGAIN));
    timeline.inc(1, 0);
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]).0,
        Ok(ParkOutcome::Done(0)));
    // A foreign reader parks a writer, not another reader.
    let reader = timeline.create_fence(2, 0);
    crate::dri::with_registry(|r| r.get_mut(bo).unwrap().reservation.add(&reader, Usage::Read));
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]).0,
        Ok(ParkOutcome::Done(0)));
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_WRITE, fd, handle)]).0, Err(Errno::EAGAIN));
    // An answer other than the park ends the park's record (here, the
    // context was lost meanwhile).
    f.lose_with(context, -(Errno::EPROTO as i32));
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_WRITE, fd, handle)]).0, Err(Errno::EIO));
}

#[test]
fn nonblock_submit_answers_eagain_for_a_foreign_fence() {
    // M5/K6: the fence wait of a KGPU_SUBMIT_NONBLOCK submit is not a
    // park: EAGAIN is final, nothing commits, and the fence is armed so a
    // blocking re-issue would be woken.
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (handle, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let context = f.create();
    f.drain();
    let mut timeline = SwTimeline::new("sw_sync", Timeline::Static("foreign"));
    let writer = timeline.create_fence(1, 0);
    crate::dri::with_registry(|r| r.get_mut(bo).unwrap().reservation.add(&writer, Usage::Write));
    let next = f.table.kgpu_parts().0.next_seqno;
    f.write_buffers(&[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]);
    let mut arg = submit_arg(context, 16, 1);
    arg[4..8].copy_from_slice(&abi::KGPU_SUBMIT_NONBLOCK.to_le_bytes());
    assert_eq!(f.request(SUBMIT, &mut arg), Err(Errno::EAGAIN));
    assert!(crate::wait_park::take_eagain_final());
    assert!(f.drain().is_empty());
    assert_eq!((f.pinned(), f.table.kgpu_parts().0.next_seqno), (0, next));
    timeline.inc(1, 0);
    assert_eq!(f.request(SUBMIT, &mut arg), Ok(ParkOutcome::Done(0)));
    assert!(!crate::wait_park::take_eagain_final());
}

#[test]
fn kgpu_writer_fence_does_not_park_kgpu_reader() {
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (handle, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let a = f.create();
    let b = f.create();
    f.drain();
    let (_, _) = submit_v2(&mut f, a, &[bo_entry(abi::KGPU_ACCESS_WRITE, fd, handle)]);
    assert!(!fences_of(bo, false)[0].is_signaled());
    // Another context's read is ordered behind the write in the one ring.
    assert_eq!(submit_v2(&mut f, b, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]).0, Ok(ParkOutcome::Done(0)));
    assert_eq!(submit_v2(&mut f, b, &[bo_entry(abi::KGPU_ACCESS_WRITE, fd, handle)]).0, Ok(ParkOutcome::Done(0)));
}

#[test]
fn restart_recreates_live_bos() {
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (a_handle, a) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let (b_handle, b) = gpu_bo(&mut f, fd, DRM_FORMAT_XBGR8888);
    let context = f.create();
    let (_, _) = submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_WRITE, fd, a_handle)]);
    f.drain();
    assert_eq!(f.table.kgpu_reset(0), RESTART_DELAY_MS);
    // While the device is down nothing is queued: a BO made now, and one
    // released now (b), change only the device's table.
    let (_, c) = gpu_bo(&mut f, fd, DRM_FORMAT_XRGB8888);
    gem_close(&mut f, fd, b_handle);
    f.table.kgpu_settle(&f.host);
    assert!(f.drain().is_empty());
    assert!(crate::dri::with_registry(|r| r.get(b).is_none()));
    // The replacement executor first gets every live BO, zeroed, in id
    // order, then the display state (Task 8a: here a dark CRTC, no LUT,
    // no cursor); the in-flight hold on `a` died with the dead executor.
    crate::exec_control::tests::take_kgpu_kicks();
    f.table.kgpu_set_renderer(&f.host, true);
    assert_eq!(crate::exec_control::tests::take_kgpu_kicks(), 1, "the host is told of the replay");
    let replay = decoded(&f.drain());
    assert_eq!(replay[..2], [
        (SubmissionKind::BoCreate, create_payload(a, DRM_FORMAT_ARGB8888), vec![]),
        (SubmissionKind::BoCreate, create_payload(c, DRM_FORMAT_XRGB8888), vec![]),
    ]);
    assert_eq!(kinds(&replay[2..]), vec![SubmissionKind::Display; 3]);
    assert_eq!(crate::dri::with_registry(|r| r.get(a).map(|bo| bo.refcount)), Some(1));
}

// --- The GPU hang watchdog (ruling F17) ---

const T: u64 = GPU_HANG_TIMEOUT_NS;

/// Retire `seqno` of `context` as the executor reports it at host
/// monotonic time `now_ns`.
fn retire_at<H: HostIO>(f: &mut Fixture<H>, context: u32, seqno: u64, now_ns: u64) {
    let mut bytes = [0u8; abi::COMPLETION_SIZE];
    encode_completion(&mut bytes, &Completion {
        kind: CompletionKind::Retired, context, seqno, status: 0, aux: 0, time_us: 0,
    }).unwrap();
    let (device, groups) = f.table.kgpu_parts();
    device.complete(groups, &bytes, now_ns as i64).unwrap();
}

fn watchdog<H: HostIO>(f: &mut Fixture<H>, now_ns: u64) -> i64 {
    f.table.kgpu_watchdog(&mut f.host, now_ns)
}

#[test]
fn gpu_hang_resets_after_the_timeout() {
    let mut f = grouped();
    let context = f.create();
    let (_, seqno) = f.submit(context, 0);
    let fence = f.export(context, seqno).unwrap();
    assert_eq!(watchdog(&mut f, 5 * T), -1, "work still queued is not the GPU's yet");
    f.drain_at(1_000);
    assert_eq!(watchdog(&mut f, 1_000), T as i64);
    assert_eq!(watchdog(&mut f, 1_000 + T - 1), 1);
    // No progress for the whole timeout: a hang, reported once.
    assert_eq!(watchdog(&mut f, 1_000 + T), 0);
    assert_eq!(watchdog(&mut f, 1_000 + 2 * T), -1);
    // The host resets the device through the ordinary path.
    assert_eq!(f.table.kgpu_reset(1_000 + T), RESTART_DELAY_MS);
    assert_eq!(f.status(context), Ok((-(Errno::EIO as i32), wasm_posix_shared::kgpu::KGPU_RESET_UNKNOWN)));
    assert_eq!(f.fence_of(fence).status().get_status(), -(Errno::EIO as i32));
    assert_eq!(f.pinned(), 0);
    // The restarted device is watched afresh.
    f.table.kgpu_set_renderer(&f.host, true);
    let again = f.create();
    let (_, _) = f.submit(again, 0);
    f.drain_at(2 * T);
    assert_eq!(watchdog(&mut f, 2 * T), T as i64);
}

#[test]
fn slow_progressing_device_does_not_trip() {
    // Each retirement restarts the timeout, as each job completion restarts
    // the DRM scheduler's: a long backlog that keeps retiring is not hung.
    let mut f = grouped();
    let context = f.create();
    let seqnos: Vec<u64> = (0..3).map(|_| f.submit(context, 0).1).collect();
    f.drain_at(0);
    retire_at(&mut f, context, seqnos[0], 8_000_000_000);
    assert_eq!(watchdog(&mut f, 12_000_000_000), 6_000_000_000, "8 s + 10 s");
    retire_at(&mut f, context, seqnos[1], 16_000_000_000);
    // The host calls when asked, at 18 s: progress at 16 s moves it to 26.
    assert_eq!(watchdog(&mut f, 18_000_000_000), 8_000_000_000, "26 s total, but progress at 16 s");
    // The last one then makes no progress for the whole timeout.
    assert_eq!(watchdog(&mut f, 26_000_000_000), 0);
}

#[test]
fn parked_submitter_released_by_hang_reset() {
    // The reviewer's case: a submission parked on a foreign fence while
    // the GPU worker hangs undetected. The watchdog
    // resets the device, and the parked request, re-executed, answers EIO
    // instead of waiting forever.
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (handle, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let context = f.create();
    let (_, busy) = f.submit(context, 0);
    f.drain_at(0);
    let mut timeline = SwTimeline::new("sw_sync", Timeline::Static("never"));
    let writer = timeline.create_fence(1, 0);
    crate::dri::with_registry(|r| r.get_mut(bo).unwrap().reservation.add(&writer, Usage::Write));
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]).0, Err(Errno::EAGAIN));
    assert_eq!(watchdog(&mut f, 0), T as i64);
    assert_eq!(watchdog(&mut f, T), 0, "submission {busy} hung");
    f.table.kgpu_reset(T);
    assert_eq!(submit_v2(&mut f, context, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]).0, Err(Errno::EIO));
}

// --- Task 5 review M8 ---

#[test]
fn failed_kgpu_fence_polls_readable() {
    // Linux's sync_file_poll reports an error-signaled fence readable, as a
    // signaled one: a lost context's pending point must not hang poll().
    let mut f = grouped();
    let context = f.create();
    let seqno = f.submit_drained(context);
    let fd = f.export(context, seqno).unwrap();
    assert!(!f.readable(fd));
    f.lose_with(context, -(Errno::EPROTO as i32));
    assert_eq!(f.fence_of(fd).status().get_status(), -(Errno::EIO as i32));
    assert!(f.readable(fd));
}

#[test]
fn a_failed_clock_read_keeps_the_last_time() {
    let mut device = KgpuDevice::new();
    assert_eq!(device.completion_time(Ok(500)), 500);
    assert_eq!(device.completion_time(Err(Errno::EINVAL)), 500, "not 0");
    assert_eq!(device.completion_time(Ok(400)), 500, "never earlier than a time already used");
    assert_eq!(device.completion_time(Ok(900)), 900);
}

/// A `width`x`height` kgpu BO request on DRM file `fd`.
fn sized_bo<H: HostIO>(f: &mut Fixture<H>, fd: i32, width: u32, height: u32) -> Result<(), Errno> {
    let mut buf = [0u8; 16];
    for (i, v) in [width, height, DRM_FORMAT_ARGB8888, 5].into_iter().enumerate() {
        buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    ioctl(f, fd, DRM_IOCTL_WPK_CREATE_GPU_BO, &mut buf)
}

#[test]
fn oversize_kgpu_bo_is_einval() {
    // Task 6 review C1: a BO larger than the executor accepts
    // (`MAX_SURFACE_DIM`, which `REQUIRED_LIMITS` guarantees of WebGL) is
    // a synchronous EINVAL, as on Linux, and never reaches the executor.
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let max = crate::dri::bo::KGPU_BO_MAX_DIM;
    assert_eq!(max, kgpu_stream::MAX_SURFACE_DIM);
    assert_eq!(sized_bo(&mut f, fd, max + 1, 4), Err(Errno::EINVAL));
    assert_eq!(sized_bo(&mut f, fd, 4, max + 1), Err(Errno::EINVAL));
    assert_eq!(sized_bo(&mut f, fd, 16384, 16384), Err(Errno::EINVAL));
    f.table.kgpu_settle(&f.host);
    assert!(f.drain().is_empty());
    assert_eq!(sized_bo(&mut f, fd, max, 1), Ok(()));
}

#[test]
fn kgpu_bo_budget_is_enomem_until_storage_is_released() {
    // Task 6 review C1: live kgpu BO storage is bounded machine-wide
    // (`KGPU_BO_BUDGET_BYTES`); past it allocation is ENOMEM, and a
    // final release gives the bytes back.
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let max = crate::dri::bo::KGPU_BO_MAX_DIM;
    let one = u64::from(max) * u64::from(max) * 4;
    let fit = crate::dri::bo::KGPU_BO_BUDGET_BYTES / one;
    assert!(fit >= 1);
    let mut handles = Vec::new();
    for _ in 0..fit {
        let mut buf = [0u8; 16];
        for (i, v) in [max, max, DRM_FORMAT_ARGB8888, 5].into_iter().enumerate() {
            buf[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        ioctl(&mut f, fd, DRM_IOCTL_WPK_CREATE_GPU_BO, &mut buf).unwrap();
        handles.push(u32_at(&buf, 8));
    }
    assert_eq!(sized_bo(&mut f, fd, max, max), Err(Errno::ENOMEM));
    assert_eq!(crate::dri::with_registry(|r| r.kgpu_bytes()), fit * one);
    gem_close(&mut f, fd, handles[0]);
    assert_eq!(sized_bo(&mut f, fd, max, max), Ok(()));
}

#[test]
fn watchdog_call_past_its_deadline_is_a_host_stall() {
    // Task 6 review I1: the host asked to be called at 10 s, but its own
    // thread was stalled until 30 s (sleep, a frozen tab). That says
    // nothing about the GPU: the timeout restarts, and a hang needs a
    // whole further timeout of no progress, asked for on time.
    let mut f = grouped();
    let context = f.create();
    let _ = f.submit(context, 0);
    f.drain_at(0);
    assert_eq!(watchdog(&mut f, 0), T as i64);
    let late = T + crate::dri::kgpu::WATCHDOG_STALL_SLACK_NS + 1;
    assert_eq!(watchdog(&mut f, late), T as i64, "restarted, not hung");
    assert_eq!(watchdog(&mut f, late + T), 0, "on time, no progress: hung");
}

#[test]
fn watchdog_first_call_past_the_timeout_is_a_host_stall() {
    // A first call that finds the timeout passed was never asked for: the
    // host was stalled between forwarding and asking.
    let mut f = grouped();
    let context = f.create();
    let _ = f.submit(context, 0);
    f.drain_at(0);
    assert_eq!(watchdog(&mut f, 3 * T), T as i64);
    // Within the slack of the time it asked for, it judges.
    assert_eq!(watchdog(&mut f, 4 * T + 1), 0);
}

#[test]
fn drain_without_a_clock_keeps_the_last_time() {
    // Task 6 review M2: a failed clock read stamps forwarding with the
    // last time read, never 0, which would trip the watchdog at once.
    let mut f = grouped();
    let context = f.create();
    let (_, seqno) = f.submit(context, 0);
    let device = f.table.kgpu_parts().0;
    let _ = device.completion_time(Ok(5 * T as i64));
    let mut out = vec![0u8; 1 << 16];
    assert!(device.drain_outbox_at(&mut out, Err(Errno::EINVAL)) > 0);
    assert_eq!(device.in_flight.get(&seqno).and_then(|w| w.forwarded_ns), Some(5 * T));
}

#[test]
fn interrupted_submit_park_commits_nothing_and_reexecutes_once() {
    // Task 6 review I2: the park is interruptible. A caught signal ends
    // the host's retry with EINTR (or SA_RESTART resubmits it); either
    // way nothing committed, so the re-executed request, once the fence
    // signals, commits exactly one submission.
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (handle, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let context = f.create();
    f.drain();
    let mut timeline = SwTimeline::new("sw_sync", Timeline::Static("foreign"));
    let writer = timeline.create_fence(1, 0);
    crate::dri::with_registry(|r| r.get_mut(bo).unwrap().reservation.add(&writer, Usage::Write));
    let next = f.table.kgpu_parts().0.next_seqno;
    let entry = [bo_entry(abi::KGPU_ACCESS_READ, fd, handle)];
    for _ in 0..3 {
        // Each attempt (the first, and each re-issue after EINTR) parks
        // with no effect and holds no signal.
        assert_eq!(submit_v2(&mut f, context, &entry).0, Err(Errno::EAGAIN));
        assert_eq!((f.pinned(), f.table.kgpu_parts().0.next_seqno), (0, next));
    }
    assert!(f.drain().is_empty());
    timeline.inc(1, 0);
    let (result, seqno) = submit_v2(&mut f, context, &entry);
    assert_eq!(result, Ok(ParkOutcome::Done(0)));
    assert_eq!(seqno, next);
    assert_eq!(kinds(&decoded(&f.drain())), vec![SubmissionKind::Submit]);
}

#[test]
fn caught_signal_ends_a_parked_submit_with_eintr() {
    // Defect D1 (ruling F18): the kgpu import's requests defer signal
    // delivery, so the host's blocking retry never ends the park itself.
    // The kernel answers EINTR, with nothing committed, while a caught
    // signal is pending for the caller; a blocked or ignored one leaves
    // the park alone, and once the signal is delivered the re-issued call
    // parks again.
    use crate::signal::{SignalAction, SignalHandler};
    use wasm_posix_shared::signal::{SIGCHLD, SIGUSR1};
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (handle, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let context = f.create();
    f.drain();
    let mut timeline = SwTimeline::new("sw_sync", Timeline::Static("foreign"));
    let writer = timeline.create_fence(1, 0);
    crate::dri::with_registry(|r| r.get_mut(bo).unwrap().reservation.add(&writer, Usage::Write));
    let next = f.table.kgpu_parts().0.next_seqno;
    let entry = [bo_entry(abi::KGPU_ACCESS_READ, fd, handle)];
    let pid = f.pid;
    let proc = f.table.get_mut(pid).unwrap();
    proc.signals
        .set_action(SIGUSR1, SignalAction { handler: SignalHandler::Handler(1), ..SignalAction::default() })
        .unwrap();
    assert_eq!(submit_v2(&mut f, context, &entry).0, Err(Errno::EAGAIN));

    // Blocked: still a park.
    let proc = f.table.get_mut(pid).unwrap();
    proc.set_blocked_for(pid, crate::signal::sig_bit(SIGUSR1));
    proc.raise_signal(SIGUSR1);
    proc.main_thread_signals.raise(SIGCHLD);
    assert_eq!(submit_v2(&mut f, context, &entry).0, Err(Errno::EAGAIN), "blocked or ignored");

    // Unblocked: EINTR, with nothing pinned, numbered or queued.
    f.table.get_mut(pid).unwrap().set_blocked_for(pid, 0);
    assert_eq!(submit_v2(&mut f, context, &entry).0, Err(Errno::EINTR));
    assert_eq!((f.pinned(), f.table.kgpu_parts().0.next_seqno), (0, next));
    assert!(f.drain().is_empty());

    // Delivered (as the guest's checkpoint does): the re-issue parks again.
    let (proc, locks) = f.table.task_and_advisory_locks(pid, pid).unwrap();
    let delivered = crate::signal::dequeue_caught_signal_for_task(proc, locks, &mut f.host, pid).unwrap();
    assert_eq!(delivered.map(|signal| signal.signum), Some(SIGUSR1));
    assert_eq!(submit_v2(&mut f, context, &entry).0, Err(Errno::EAGAIN));

    timeline.inc(1, 0);
    let (result, seqno) = submit_v2(&mut f, context, &entry);
    assert_eq!((result, seqno), (Ok(ParkOutcome::Done(0)), next));
}

#[test]
fn read_listed_bo_fence_waits_for_no_other_reader() {
    // Ruling F19 (slice 5 Task 9): the driver lists a BO a stream only
    // samples READ, and the kernel adds that submission's fence as a
    // reader. A compositor's pending read of a client buffer then holds
    // back only writers: another reader (a second context's sampling, or a
    // CPU reader's implicit wait) waits for nothing, while the client's
    // next write waits for the read.
    let _g = display();
    let mut f = grouped();
    let fd = open_drm(&mut f);
    let (handle, bo) = gpu_bo(&mut f, fd, DRM_FORMAT_ARGB8888);
    let compositor = f.create();
    let other = f.create();
    f.drain();
    assert_eq!(submit_v2(&mut f, compositor, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]).0,
        Ok(ParkOutcome::Done(0)));
    let read = fences_of(bo, true);
    assert_eq!(read.len(), 1, "a writer waits for the pending read");
    assert!(!read[0].is_signaled());
    assert!(fences_of(bo, false).is_empty(), "a reader waits for no other reader");
    assert_eq!(submit_v2(&mut f, other, &[bo_entry(abi::KGPU_ACCESS_READ, fd, handle)]).0,
        Ok(ParkOutcome::Done(0)));
    assert!(fences_of(bo, false).is_empty(), "two pending reads still hold back no reader");
    assert_eq!(fences_of(bo, true).len(), 2);
}
