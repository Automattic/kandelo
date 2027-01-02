// Readbacks: where their bytes go, and what waits for them.

/// A submission in the worker's hands, whose buffer 0 it may read back into and
/// whose buffer 1 it may not.
fn forwarded() -> (Fixture<impl HostIO>, u32, u64) {
    let mut f = grouped();
    let context = f.create();
    let (result, seqno) = submit_v2(&mut f, context, &[
        abi::KgpuBufferV2::memory(u64::from(DATA), PAGE, KGPU_ACCESS_WRITE),
        abi::KgpuBufferV2::memory(u64::from(STREAM), 64, KGPU_ACCESS_READ),
    ]);
    assert_eq!(result, Ok(ParkOutcome::Done(0)));
    f.drain();
    (f, context, seqno)
}

fn readback(ordinal: u32, context: u32, seqno: u64, offset: u32, len: u32) -> Readback {
    Readback { ordinal, context, seqno, buffer: 0, offset, len }
}

impl<H: HostIO> Fixture<H> {
    fn readback(&mut self, readback: Readback) -> Result<Vec<Extent>, Errno> {
        self.table.kgpu_readback(&mut self.host, readback)
    }

    /// The worker reports `kind`, having posted `posted` readbacks.
    fn report(&mut self, kind: CompletionKind, context: u32, seqno: u64, posted: u32) {
        let mut bytes = [0u8; abi::COMPLETION_SIZE];
        encode_completion(&mut bytes, &Completion { kind, context, seqno, status: 0, aux: posted, time_us: 0 }).unwrap();
        self.table.kgpu_complete(&mut self.host, &bytes).unwrap();
    }

    /// The host's next call of the device after it wrote a readback.
    fn written(&mut self) {
        assert!(self.table.kgpu_completions_due());
        self.table.kgpu_complete(&mut self.host, &[]).unwrap();
    }
}

#[test]
fn a_readback_goes_to_its_place_in_the_buffer() {
    let (mut f, context, seqno) = forwarded();
    let all = f.extents(DATA, PAGE);
    assert_eq!(f.readback(readback(0, context, seqno, 0, PAGE)), Ok(all.clone()));
    // From the middle of the buffer, across its page boundary.
    let expected = f.extents(DATA + 100, PAGE - 200);
    assert_eq!(f.readback(readback(1, context, seqno, 100, PAGE - 200)), Ok(expected));
    assert_eq!(f.readback(readback(2, context, seqno, PAGE, 0)), Ok(vec![]));
}

#[test]
fn a_completion_waits_for_the_readbacks_before_it() {
    let (mut f, context, seqno) = forwarded();
    let waiter = parked(f.request(WAIT, &mut wait_arg(context, seqno, -1)));
    f.report(CompletionKind::Retired, context, seqno, 2);
    // What comes after it waits too, whatever it counts.
    f.report(CompletionKind::ContextReady, context, 0, 0);
    f.table.kgpu_settle(&f.host);
    assert_eq!((decisions().len(), f.pinned() > 0), (0, true));
    f.readback(readback(0, context, seqno, 0, 8)).unwrap();
    assert!(!f.table.kgpu_completions_due());
    f.readback(readback(1, context, seqno, 8, 8)).unwrap();
    f.table.kgpu_settle(&f.host);
    assert_eq!(decisions().len(), 0, "the host has yet to write the bytes");
    f.written();
    f.table.kgpu_settle(&f.host);
    let done = decisions();
    assert_eq!((done.len(), done[0].generation, done[0].value), (1, waiter, 0));
    assert_eq!(f.pinned(), 0);
}

#[test]
fn a_loss_waits_for_the_readbacks_before_it() {
    let (mut f, context, seqno) = forwarded();
    f.report(CompletionKind::ContextLost, context, seqno, 1);
    assert!(f.pinned() > 0);
    f.readback(readback(0, context, seqno, 0, 8)).unwrap();
    f.written();
    assert_eq!(f.pinned(), 0);
}

#[test]
fn a_readback_that_fits_no_submission_stops_the_worker() {
    use wasm_posix_shared::device_notice_wire::{GPU_WORKER_STOP, KIND_GPU_WORKER};
    let bad: [fn(u32, u64) -> Readback; 9] = [
        |c, s| readback(0, c, s, 0, PAGE + 1),
        |c, s| readback(0, c, s, PAGE - 4, 5),
        |c, s| readback(0, c, s, u32::MAX, 1),
        |c, s| Readback { buffer: 1, ..readback(0, c, s, 0, 4) },
        |c, s| Readback { buffer: 2, ..readback(0, c, s, 0, 4) },
        |c, s| readback(0, c, s + 1, 0, 4),
        |c, s| readback(0, c + 1, s, 0, 4),
        // One was dropped, or came twice.
        |c, s| readback(1, c, s, 0, 4),
        |c, s| readback(u32::MAX, c, s, 0, 4),
    ];
    for (case, bad) in bad.into_iter().enumerate() {
        let (mut f, context, seqno) = forwarded();
        let (device, groups) = f.table.kgpu_parts();
        device.attach(groups, true, true);
        f.table.kgpu_kick_if_filled(&f.host, false);
        let (device, groups) = f.table.kgpu_parts();
        device.start_for_work(groups, 0);
        crate::device_notice::take(usize::MAX);
        assert_eq!(f.readback(bad(context, seqno)), Err(Errno::EPROTO), "case {case}");
        let notices = crate::device_notice::take(usize::MAX);
        assert_eq!(notices.iter().map(|n| (n.kind, n.status)).collect::<Vec<_>>(), [(KIND_GPU_WORKER, GPU_WORKER_STOP)]);
    }
}

#[test]
fn a_readback_after_its_completion_is_refused() {
    let (mut f, context, seqno) = forwarded();
    f.report(CompletionKind::Retired, context, seqno, 0);
    assert_eq!(f.pinned(), 0, "its frames may be another program's by now");
    assert_eq!(f.readback(readback(0, context, seqno, 0, 4)), Err(Errno::EPROTO));
}

#[test]
fn a_new_worker_counts_from_zero() {
    let (mut f, context, seqno) = forwarded();
    f.readback(readback(0, context, seqno, 0, 4)).unwrap();
    f.report(CompletionKind::Retired, context, seqno, 9);
    f.table.kgpu_reset(0);
    f.table.kgpu_set_renderer(&f.host, true);
    assert!(!f.table.kgpu_completions_due());
    let context = f.create();
    let (_, seqno) = submit_v2(&mut f, context, &[abi::KgpuBufferV2::memory(u64::from(DATA), 16, KGPU_ACCESS_WRITE)]);
    f.drain();
    f.readback(readback(0, context, seqno, 0, 16)).unwrap();
}

#[test]
fn a_vblanks_age_grows_while_it_waits() {
    let (_g, mut d) = computer();
    let (fb, _, _) = d.gpu_fb(640, 480);
    d.modeset(fb);
    d.ring();
    let vblank = Completion {
        kind: CompletionKind::Vblank, context: kms::CRTC_ID, seqno: display_seq(), status: 0, aux: 1, time_us: 500 };
    let mut held = super::super::super::super::readback::Readbacks::new();
    held.hold(vec![vblank], 1_000_000);
    assert_eq!(held.next_completion(9_000_000), None);
    let mut held = super::super::super::super::readback::Readbacks::new();
    held.hold(vec![Completion { aux: 0, ..vblank }], 1_000_000);
    assert_eq!(held.next_completion(9_000_000).map(|record| record.time_us), Some(8_500));
}
