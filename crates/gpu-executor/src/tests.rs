//! Native executor tests over the recording backend.
//!
//! These drive `Executor::handle_record` with records encoded by the shared
//! kernel-host codec and streams encoded by `kgpu_stream::Encoder`, the same
//! producers the kernel and the guest driver use, so a format drift breaks
//! these tests rather than a browser run.
//!
//! Most cases ask for one record's answer (`Answer::answer`): a submit's
//! `Retired` is deferred to its batch's fence (protocol 2, ruling G3), so
//! the helper flushes the batch the record is alone in and polls it, which
//! the recording backend's unheld fences signal at once. The
//! fence cases at the end drive `flush` and `poll` themselves.

use super::*;
use crate::backend::{Call, DepthStencilRegion, ReadTarget, RecordingBackend, Twin};
use kgpu_stream::RECORD_HEADER_SIZE;
use kgpu_stream::{
    CLEAR_COLOR_BIT, CLEAR_DEPTH_BIT, CLEAR_STENCIL_BIT, Encoder, MAX_SURFACE_DIM, StateBlock,
};
use wasm_posix_shared::kgpu::{
    BufferSpec, COMPLETION_SIZE, Extent, KGPU_ACCESS_READ, KGPU_ACCESS_WRITE, SubmissionHeader, SubmissionKind,
    encode_submission,
};
use std::vec;

const EPROTO: i32 = -71;
const EINVAL: i32 = -22;
const ENODEV: i32 = -19;
const EEXIST: i32 = -17;
const ENOSPC: i32 = -28;
const EBUSY: i32 = -16;
const EIO: i32 = -5;
const ENOENT: i32 = -2;
const ENOTSUP: i32 = -95;

/// A readback's target: `len` bytes at the start of entry `buffer` of
/// submission `seqno`'s table.
fn target(seqno: u64, buffer: u32, len: u32) -> ReadTarget {
    ReadTarget { seqno, buffer, offset: 0, len }
}

fn ext(offset: u64, len: u32) -> Extent {
    Extent {
        offset,
        len,
        pad: 0,
    }
}

fn control(kind: SubmissionKind, context: u32) -> Vec<u8> {
    let mut out = vec![0u8; 64];
    let n = encode_submission(
        &mut out,
        &SubmissionHeader {
            kind,
            context,
            seqno: 0,
        },
        &[],
        &[],
        &[],
    )
    .unwrap();
    out.truncate(n);
    out
}

/// A submit record whose stream is one extent of `stream_len` bytes, which
/// is what the worker shell copies contiguously into executor memory.
fn submit(context: u32, seqno: u64, stream_len: usize, buffers: &[(u32, &[Extent])]) -> Vec<u8> {
    let specs: Vec<BufferSpec<'_>> = buffers
        .iter()
        .map(|(access, extents)| BufferSpec {
            access: *access,
            bo: 0,
            extents,
        })
        .collect();
    let mut out = vec![0u8; 4096];
    let n = encode_submission(
        &mut out,
        &SubmissionHeader {
            kind: SubmissionKind::Submit,
            context,
            seqno,
        },
        &[ext(0x1000, stream_len as u32)],
        &specs,
        &[],
    )
    .unwrap();
    out.truncate(n);
    out
}

fn stream(context: u32, body: impl FnOnce(&mut Encoder<'_>)) -> Vec<u8> {
    let mut out = vec![0u8; 4096];
    let mut e = Encoder::new(&mut out, context);
    body(&mut e);
    let n = e.finish().unwrap();
    out.truncate(n);
    out
}

/// The surface every `clear_and_read` stream creates and binds.
const SURFACE: u32 = 1;

/// Create and bind a 4x4 surface, then clear it and read it back: the
/// first stream a context submits.
fn clear_and_read(context: u32) -> Vec<u8> {
    stream(context, |e| {
        e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(SURFACE).unwrap();
        e.viewport(0, 0, 4, 4).unwrap();
        e.clear_color(0.2, 0.4, 0.6, 1.0).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
        e.read_pixels(0, 0, 4, 4, 0x1401, 0).unwrap();
    })
}

/// Clear and read back the already bound surface: a later stream.
fn clear_again(context: u32) -> Vec<u8> {
    stream(context, |e| {
        e.clear(CLEAR_COLOR_BIT).unwrap();
        e.read_pixels(0, 0, 4, 4, 0x1401, 0).unwrap();
    })
}

/// The calls `clear_and_read` makes for `context`, reading into `dst`.
fn clear_and_read_calls(context: u32, dst: ReadTarget) -> Vec<Call> {
    vec![
        Call::CreateSurface {
            context,
            surface: SURFACE,
            width: 4,
            height: 4,
            depth_bits: 0,
            stencil_bits: 0, rgb: false,
        },
        Call::BindSurface {
            context,
            surface: SURFACE,
        },
        Call::Viewport {
            context,
            x: 0,
            y: 0,
            w: 4,
            h: 4,
        },
        Call::ClearColor {
            context,
            rgba: [0.2, 0.4, 0.6, 1.0],
        },
        Call::Clear {
            context,
            mask: 0x4000,
        },
        Call::ReadPixels {
            type_: tex::UNSIGNED_BYTE,
            context,
            x: 0,
            y: 0,
            w: 4,
            h: 4,
            dst,
        },
    ]
}

fn completion(kind: CompletionKind, context: u32, seqno: u64, status: i32) -> Completion {
    Completion {
        kind,
        context,
        seqno,
        status,
        aux: 0,
        time_us: 0,
    }
}

/// One record's answer: its immediate completion, or for a submit the
/// `Retired` its own batch's fence gives.
trait Answer {
    fn answer(&mut self, record: &[u8], stream: &[u8]) -> Completion;
}

impl<B: Backend> Answer for Executor<B> {
    fn answer(&mut self, record: &[u8], stream: &[u8]) -> Completion {
        if let Some(done) = self.handle_record(record, stream) {
            return done;
        }
        self.flush();
        let mut out = self.poll(usize::MAX);
        assert_eq!(out.len(), 1, "one deferred answer: {out:?}");
        out.pop().unwrap()
    }
}

fn recording() -> Executor<RecordingBackend> {
    Executor::new(RecordingBackend::new())
}

fn create(exec: &mut Executor<impl Backend>, context: u32) -> Completion {
    exec.answer(&control(SubmissionKind::ContextCreate, context), &[])
}

#[test]
fn clear_and_readback_records_calls() {
    let mut exec = recording();
    assert_eq!(
        create(&mut exec, 7),
        completion(CompletionKind::ContextReady, 7, 0, 0)
    );

    // 64 bytes of destination, split across two discontiguous frames.
    let dst = [ext(0x2000, 40), ext(0x9000, 24)];
    let s = clear_and_read(7);
    let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::Retired, 7, 1, 0)
    );

    let mut expected = vec![Call::CreateContext { context: 7 }];
    // The backend is handed the entry and the length the read fills, never
    // the guest extents: the GPU worker posts the bytes, and the kernel
    // worker writes them (ruling G5).
    expected.extend(clear_and_read_calls(7, target(1, 0, 64)));
    assert_eq!(exec.backend().calls, expected);
}

#[test]
fn version_23_stream_from_an_already_linked_program_runs() {
    // A GL program links the driver statically, so one linked before the
    // version 24 bump keeps submitting version 23 streams. Their records are
    // encoded as before, and the executor runs them unchanged.
    let mut exec = recording();
    create(&mut exec, 7);
    let mut s = clear_and_read(7);
    s[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
    let dst = [ext(0x2000, 64)];
    let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(exec.answer(&r, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let mut expected = vec![Call::CreateContext { context: 7 }];
    expected.extend(clear_and_read_calls(7, target(1, 0, 64)));
    assert_eq!(exec.backend().calls, expected);
}

#[test]
fn stream_context_mismatch_faults_context() {
    let mut exec = recording();
    create(&mut exec, 7);
    create(&mut exec, 8);
    let dst = [ext(0x2000, 64)];

    // Context 7 submits a stream that names context 8.
    let s = clear_and_read(8);
    let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::ContextLost, 7, 1, EPROTO)
    );

    // Nothing ran, for either context; only 7 was released.
    assert_eq!(
        exec.backend().calls,
        vec![
            Call::CreateContext { context: 7 },
            Call::CreateContext { context: 8 },
            Call::DestroyContext { context: 7 },
        ]
    );

    // The fault is sticky for 7 and invisible to 8.
    let s7 = clear_and_read(7);
    let r7 = submit(7, 2, s7.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r7, &s7),
        completion(CompletionKind::ContextLost, 7, 2, EIO)
    );
    let s8 = clear_and_read(8);
    let r8 = submit(8, 3, s8.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r8, &s8),
        completion(CompletionKind::Retired, 8, 3, 0)
    );
    assert_eq!(exec.backend().calls.len(), 3 + 6);
}

#[test]
fn readpixels_into_read_only_buffer_faults() {
    let dst = [ext(0x2000, 64)];
    let s = clear_and_read(7);

    // Read-only destination.
    let mut exec = recording();
    create(&mut exec, 7);
    let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_READ, &dst)]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::ContextLost, 7, 1, EINVAL)
    );
    // Validation precedes execution: not even the surface was created.
    assert_eq!(
        exec.backend().calls,
        vec![
            Call::CreateContext { context: 7 },
            Call::DestroyContext { context: 7 },
        ]
    );

    // A write buffer one byte short of w*h*4.
    let mut exec = recording();
    create(&mut exec, 7);
    let short = [ext(0x2000, 40), ext(0x9000, 23)];
    let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &short)]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::ContextLost, 7, 1, EINVAL)
    );

    // A buffer index past the table.
    let mut exec = recording();
    create(&mut exec, 7);
    let r = submit(7, 1, s.len(), &[]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::ContextLost, 7, 1, EINVAL)
    );

    // Negative dimensions are not a huge unsigned read.
    let mut exec = recording();
    create(&mut exec, 7);
    let neg = stream(7, |e| {
        e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(SURFACE).unwrap();
        e.read_pixels(0, 0, -1, -1, 0x1401, 0).unwrap();
    });
    let r = submit(7, 1, neg.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r, &neg),
        completion(CompletionKind::ContextLost, 7, 1, EINVAL)
    );
}

#[test]
fn nonzero_reserved_or_record_flags_fault() {
    let dst = [ext(0x2000, 64)];
    for at in [6usize, 16 + 2] {
        let mut exec = recording();
        create(&mut exec, 7);
        let mut s = clear_and_read(7);
        s[at] = 1;
        let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
        assert_eq!(
            exec.answer(&r, &s),
            completion(CompletionKind::ContextLost, 7, 1, EPROTO),
            "byte {at}"
        );
        assert_eq!(exec.backend().calls.len(), 2, "byte {at}: nothing may run");
    }
    // A flag on a later record also stops the whole stream before any of it
    // runs.
    let mut exec = recording();
    create(&mut exec, 7);
    let mut s = clear_and_read(7);
    let last = s.len() - (8 + 20);
    s[last + 2] = 0x80;
    let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::ContextLost, 7, 1, EPROTO)
    );
    assert_eq!(exec.backend().calls.len(), 2);
}

#[test]
fn refused_stream_names_its_cause() {
    // Slice 6 Task 5: a stream refused before it runs faults its context
    // with no WebGL error to report, so the executor's diagnostic names
    // where the stream was refused. One line per refusal.
    let dst = [ext(0x2000, 64)];
    let cases: [(&dyn Fn(&mut Vec<u8>), i32, &str); 3] = [
        (&|s: &mut Vec<u8>| s[6] = 1, EPROTO,
            "the stream header's reserved field, context or length disagrees with the submission: EPROTO"),
        (&|s: &mut Vec<u8>| { let last = s.len() - (8 + 24); s[last + 2] = 0x80; }, EPROTO,
            "record 5 does not decode (BadField { op: 4 }): EPROTO"),
        (&|s: &mut Vec<u8>| s[4] = 0, EPROTO, "the stream header does not decode (BadVersion): EPROTO"),
    ];
    for (break_it, status, cause) in cases {
        let mut exec = recording();
        create(&mut exec, 7);
        let mut s = clear_and_read(7);
        break_it(&mut s);
        let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
        assert_eq!(exec.answer(&r, &s), completion(CompletionKind::ContextLost, 7, 1, status), "{cause}");
        assert_eq!(
            exec.backend().diags,
            vec![std::format!("kgpu: context 7 seqno 1 refused its stream before running: {cause}")]
        );
    }
}

#[test]
fn stream_length_must_match_record_and_header() {
    let dst = [ext(0x2000, 64)];
    let s = clear_and_read(7);

    // The record's stream extents describe a different length than the
    // shell copied.
    let mut exec = recording();
    create(&mut exec, 7);
    let r = submit(7, 1, s.len() + 4, &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::ContextLost, 7, 1, EPROTO)
    );

    // Bytes past the header's record_bytes.
    let mut exec = recording();
    create(&mut exec, 7);
    let mut long = s.clone();
    long.extend_from_slice(&[0; 8]);
    let r = submit(7, 1, long.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r, &long),
        completion(CompletionKind::ContextLost, 7, 1, EPROTO)
    );
}

#[test]
fn unknown_context_and_destroy() {
    let mut exec = recording();
    let s = clear_and_read(5);
    let r = submit(5, 1, s.len(), &[]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::ContextLost, 5, 1, ENOENT)
    );
    assert!(exec.backend().calls.is_empty());

    create(&mut exec, 5);
    let d = control(SubmissionKind::ContextDestroy, 5);
    assert_eq!(
        exec.answer(&d, &[]),
        completion(CompletionKind::Retired, 5, 0, 0)
    );
    assert_eq!(
        exec.answer(&d, &[]),
        completion(CompletionKind::ContextLost, 5, 0, ENOENT)
    );
    assert_eq!(
        exec.backend().calls,
        vec![
            Call::CreateContext { context: 5 },
            Call::DestroyContext { context: 5 },
        ]
    );
}

#[test]
fn lost_device_faults_the_submitting_context() {
    let mut exec = recording();
    create(&mut exec, 7);
    exec.backend_mut().lost = true;
    let dst = [ext(0x2000, 64)];
    let s = clear_and_read(7);
    let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::ContextLost, 7, 1, EIO)
    );
}

#[test]
fn failed_context_creation_reports_its_errno() {
    let mut exec = recording();
    exec.backend_mut().create_context_result = Err(-12);
    assert_eq!(
        create(&mut exec, 7),
        completion(CompletionKind::ContextLost, 7, 0, -12)
    );
    // A backend that reports a non-negative "error" still yields a failure.
    exec.backend_mut().create_context_result = Err(3);
    assert_eq!(
        create(&mut exec, 8),
        completion(CompletionKind::ContextLost, 8, 0, EIO)
    );
    // The backend never held either context, so neither is destroyed.
    assert!(
        !exec
            .backend()
            .calls
            .iter()
            .any(|c| matches!(c, Call::DestroyContext { .. }))
    );
}

#[test]
fn failed_surface_allocation_faults_with_its_errno() {
    let mut exec = recording();
    create(&mut exec, 7);
    exec.backend_mut().create_surface_result = Err(-12);
    let dst = [ext(0x2000, 64)];
    let s = clear_and_read(7);
    let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::ContextLost, 7, 1, -12)
    );
    // The failed create was the last command attempted, and the fault
    // released the context.
    assert_eq!(
        exec.backend().calls[1..],
        [
            Call::CreateSurface {
                context: 7,
                surface: SURFACE,
                width: 4,
                height: 4,
                depth_bits: 0,
                stencil_bits: 0,
                rgb: false,
            },
            Call::DestroyContext { context: 7 },
        ]
    );
}

#[test]
fn malformed_record_faults_named_context() {
    let mut exec = recording();
    create(&mut exec, 7);
    let mut r = control(SubmissionKind::ContextCreate, 7);
    r[0] = 99;
    assert_eq!(
        exec.answer(&r, &[]),
        completion(CompletionKind::ContextLost, 7, 0, EPROTO)
    );
    assert_eq!(
        exec.backend().calls.last(),
        Some(&Call::DestroyContext { context: 7 })
    );
    // Too short to name a context at all.
    assert_eq!(
        exec.answer(&[1, 0], &[]),
        completion(CompletionKind::ContextLost, 0, 0, EPROTO)
    );
}

#[test]
fn a_host_with_no_renderer_reports_enodev_on_create() {
    let mut exec = recording();
    exec.backend_mut().create_context_result = Err(-(wasm_posix_shared::Errno::ENODEV as i32));
    assert_eq!(
        create(&mut exec, 7),
        completion(CompletionKind::ContextLost, 7, 0, ENODEV)
    );
    // The context stays lost, as the kernel sees it, until its destroy.
    let s = clear_and_read(7);
    let r = submit(7, 1, s.len(), &[]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::ContextLost, 7, 1, EIO)
    );
    let d = control(SubmissionKind::ContextDestroy, 7);
    assert_eq!(
        exec.answer(&d, &[]),
        completion(CompletionKind::Retired, 7, 0, 0)
    );
}

/// xorshift64*: deterministic, so a failure reproduces from the iteration
/// number alone.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn bytes(&mut self, max: usize) -> Vec<u8> {
        let len = (self.next() % (max as u64 + 1)) as usize;
        (0..len).map(|_| self.next() as u8).collect()
    }
}

#[test]
fn garbage_streams_never_panic() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut exec = recording();
    // A bystander context that no garbage targets.
    create(&mut exec, 9);
    let bystander_calls = exec.backend().calls.len();
    let dst = [ext(0x2000, 64)];
    let mut faults = 0;

    for i in 0..10_000u32 {
        let context = 100 + i;
        let seqno = u64::from(i) + 1;
        assert_eq!(
            create(&mut exec, context).kind,
            CompletionKind::ContextReady
        );
        let (record, stream) = match i % 3 {
            // Garbage everywhere: record and stream.
            0 => (rng.bytes(512), rng.bytes(512)),
            // A well-formed record over a garbage stream.
            1 => {
                let s = rng.bytes(512);
                (
                    submit(context, seqno, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]),
                    s,
                )
            }
            // A valid stream header over garbage records, so the record
            // walker, not the header check, meets the noise.
            _ => {
                let body = rng.bytes(512 - 16);
                let mut s = clear_and_read(context)[..16].to_vec();
                s[12..16].copy_from_slice(&(body.len() as u32).to_le_bytes());
                s.extend_from_slice(&body);
                (
                    submit(context, seqno, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]),
                    s,
                )
            }
        };
        let c = exec.answer(&record, &stream);
        if i % 3 != 0 {
            assert_eq!(c.context, context, "iteration {i}");
            assert_eq!(c.seqno, seqno, "iteration {i}");
            if c.kind == CompletionKind::ContextLost {
                assert!(c.status < 0, "iteration {i}");
                faults += 1;
            } else {
                assert_eq!(
                    c,
                    completion(CompletionKind::Retired, context, seqno, 0),
                    "iteration {i}"
                );
            }
        }
        let d = exec.answer(&control(SubmissionKind::ContextDestroy, context), &[]);
        assert_eq!(d.context, context, "iteration {i}");
    }
    assert!(
        faults > 6_000,
        "the generator must reach the fault paths, got {faults}"
    );

    // No garbage reached the bystander, which still works.
    assert!(
        exec.backend().calls[bystander_calls..]
            .iter()
            .all(|call| !matches!(
                call,
                Call::CreateContext { context: 9 }
                    | Call::DestroyContext { context: 9 }
                    | Call::CreateSurface { context: 9, .. }
                    | Call::DestroySurface { context: 9, .. }
                    | Call::BindSurface { context: 9, .. }
                    | Call::Viewport { context: 9, .. }
                    | Call::ClearColor { context: 9, .. }
                    | Call::Clear { context: 9, .. }
                    | Call::ReadPixels { type_: tex::UNSIGNED_BYTE, context: 9, .. }
            ))
    );
    let s = clear_and_read(9);
    let r = submit(9, 99_999, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(
        exec.answer(&r, &s),
        completion(CompletionKind::Retired, 9, 99_999, 0)
    );
}

/// Submit `s` for `context` with a 64-byte write buffer and return the
/// completion.
fn run(exec: &mut Executor<RecordingBackend>, context: u32, seqno: u64, s: &[u8]) -> Completion {
    let dst = [ext(0x2000, 64)];
    let r = submit(context, seqno, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    exec.answer(&r, s)
}

/// Assert that `s` faults a fresh context 7 with `status` before any of
/// its commands reaches the backend.
fn assert_faults_before_running(s: &[u8], status: i32) {
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(
        run(&mut exec, 7, 1, s),
        completion(CompletionKind::ContextLost, 7, 1, status)
    );
    assert_eq!(
        exec.backend().calls,
        vec![
            Call::CreateContext { context: 7 },
            Call::DestroyContext { context: 7 },
        ]
    );
}

#[test]
fn surface_create_bind_clear_read() {
    let mut exec = recording();
    create(&mut exec, 7);
    // A context create allocates no surface.
    assert_eq!(
        exec.backend().calls,
        vec![Call::CreateContext { context: 7 }]
    );
    let s = stream(7, |e| {
        e.surface_create(3, 16, 8, 0, 0, 0).unwrap();
        e.surface_create(4, MAX_SURFACE_DIM, 1, 0, 0, 0).unwrap();
        e.surface_bind(3).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
        e.read_pixels(0, 0, 16, 1, 0x1401, 0).unwrap();
    });
    assert_eq!(
        run(&mut exec, 7, 1, &s),
        completion(CompletionKind::Retired, 7, 1, 0)
    );
    // The surface table persists across submissions: a later stream binds
    // the other surface and reads it without creating anything.
    let later = stream(7, |e| {
        e.surface_bind(4).unwrap();
        e.read_pixels(0, 0, 4, 1, 0x1401, 0).unwrap();
    });
    assert_eq!(
        run(&mut exec, 7, 2, &later),
        completion(CompletionKind::Retired, 7, 2, 0)
    );
    assert_eq!(
        exec.backend().calls[1..],
        [
            Call::CreateSurface {
                context: 7,
                surface: 3,
                width: 16,
                height: 8,
                depth_bits: 0,
                stencil_bits: 0,
                rgb: false,
            },
            Call::CreateSurface {
                context: 7,
                surface: 4,
                width: MAX_SURFACE_DIM,
                height: 1,
                depth_bits: 0,
                stencil_bits: 0,
                rgb: false,
            },
            Call::BindSurface {
                context: 7,
                surface: 3
            },
            Call::Clear {
                context: 7,
                mask: 0x4000
            },
            Call::ReadPixels {
                type_: tex::UNSIGNED_BYTE,
                context: 7,
                x: 0,
                y: 0,
                w: 16,
                h: 1,
                dst: target(1, 0, 64)
            },
            Call::BindSurface {
                context: 7,
                surface: 4
            },
            Call::ReadPixels {
                type_: tex::UNSIGNED_BYTE,
                context: 7,
                x: 0,
                y: 0,
                w: 4,
                h: 1,
                dst: target(2, 0, 16)
            },
        ]
    );
}

#[test]
fn clear_without_bound_surface_faults() {
    // Never bound.
    assert_faults_before_running(
        &stream(7, |e| {
            e.clear(CLEAR_COLOR_BIT).unwrap();
        }),
        EINVAL,
    );
    // Created but not bound.
    assert_faults_before_running(
        &stream(7, |e| {
            e.surface_create(1, 4, 4, 0, 0, 0).unwrap();
            e.clear(CLEAR_COLOR_BIT).unwrap();
        }),
        EINVAL,
    );
    // Bound, then unbound with name 0.
    assert_faults_before_running(
        &stream(7, |e| {
            e.surface_create(1, 4, 4, 0, 0, 0).unwrap();
            e.surface_bind(1).unwrap();
            e.surface_bind(0).unwrap();
            e.read_pixels(0, 0, 4, 4, 0x1401, 0).unwrap();
        }),
        EINVAL,
    );
    // ReadPixels alone.
    assert_faults_before_running(
        &stream(7, |e| {
            e.read_pixels(0, 0, 4, 4, 0x1401, 0).unwrap();
        }),
        EINVAL,
    );
}

#[test]
fn duplicate_surface_name_faults() {
    // Within one stream.
    assert_faults_before_running(
        &stream(7, |e| {
            e.surface_create(2, 4, 4, 0, 0, 0).unwrap();
            e.surface_create(2, 8, 8, 0, 0, 0).unwrap();
        }),
        EEXIST,
    );
    // Across streams: the first submission's surface is still live.
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(
        run(&mut exec, 7, 1, &clear_and_read(7)).kind,
        CompletionKind::Retired
    );
    let again = stream(7, |e| e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap());
    assert_eq!(
        run(&mut exec, 7, 2, &again),
        completion(CompletionKind::ContextLost, 7, 2, EEXIST)
    );
    assert_eq!(
        exec.backend().calls.last(),
        Some(&Call::DestroyContext { context: 7 })
    );
    // Names are per context: another context may use the same one.
    let mut exec = recording();
    create(&mut exec, 7);
    create(&mut exec, 8);
    assert_eq!(
        run(&mut exec, 7, 1, &clear_and_read(7)).kind,
        CompletionKind::Retired
    );
    assert_eq!(
        run(&mut exec, 8, 2, &clear_and_read(8)).kind,
        CompletionKind::Retired
    );
}

#[test]
fn surface_dim_above_max_faults() {
    for (w, h) in [
        (MAX_SURFACE_DIM + 1, 4),
        (4, MAX_SURFACE_DIM + 1),
        (0, 4),
        (4, 0),
        (u32::MAX, u32::MAX),
    ] {
        let mut exec = recording();
        create(&mut exec, 7);
        let s = stream(7, |e| e.surface_create(1, w, h, 0, 0, 0).unwrap());
        assert_eq!(
            run(&mut exec, 7, 1, &s),
            completion(CompletionKind::ContextLost, 7, 1, EINVAL),
            "{w}x{h}"
        );
        assert_eq!(exec.backend().calls.len(), 2, "{w}x{h}: nothing may run");
    }
}

#[test]
fn surface_zero_name_faults() {
    assert_faults_before_running(
        &stream(7, |e| e.surface_create(0, 4, 4, 0, 0, 0).unwrap()),
        EINVAL,
    );
    // 0 is "no surface" to bind, never a name to destroy.
    assert_faults_before_running(&stream(7, |e| e.surface_destroy(0).unwrap()), ENOENT);
    // Binding or destroying a name that was never created.
    assert_faults_before_running(&stream(7, |e| e.surface_bind(9).unwrap()), ENOENT);
    assert_faults_before_running(&stream(7, |e| e.surface_destroy(9).unwrap()), ENOENT);
    // Destroyed names are gone.
    assert_faults_before_running(
        &stream(7, |e| {
            e.surface_create(9, 4, 4, 0, 0, 0).unwrap();
            e.surface_destroy(9).unwrap();
            e.surface_bind(9).unwrap();
        }),
        ENOENT,
    );
    // Binding 0 with nothing bound is valid and does nothing else.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| e.surface_bind(0).unwrap());
    assert_eq!(
        run(&mut exec, 7, 1, &s),
        completion(CompletionKind::Retired, 7, 1, 0)
    );
    assert_eq!(
        exec.backend().calls[1..],
        [Call::BindSurface {
            context: 7,
            surface: 0
        }]
    );
}

#[test]
fn destroy_bound_surface_unbinds() {
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| {
        e.surface_create(1, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(1).unwrap();
        e.surface_destroy(1).unwrap();
    });
    assert_eq!(
        run(&mut exec, 7, 1, &s),
        completion(CompletionKind::Retired, 7, 1, 0)
    );
    assert_eq!(
        exec.backend().calls[1..],
        [
            Call::CreateSurface {
                context: 7,
                surface: 1,
                width: 4,
                height: 4,
                depth_bits: 0,
                stencil_bits: 0,
                rgb: false,
            },
            Call::BindSurface {
                context: 7,
                surface: 1
            },
            Call::DestroySurface {
                context: 7,
                surface: 1
            },
        ]
    );
    // With its bound surface destroyed, the context has none bound.
    assert_eq!(
        run(&mut exec, 7, 2, &clear_again(7)),
        completion(CompletionKind::ContextLost, 7, 2, EINVAL)
    );
    assert_eq!(exec.backend().calls.len(), 5);
    assert_eq!(
        exec.backend().calls.last(),
        Some(&Call::DestroyContext { context: 7 })
    );
    // Destroying an unbound surface leaves the bound one bound.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| {
        e.surface_create(1, 4, 4, 0, 0, 0).unwrap();
        e.surface_create(2, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(1).unwrap();
        e.surface_destroy(2).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 1, &s).kind, CompletionKind::Retired);
}

#[test]
fn destroy_context_releases_surfaces() {
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| {
        e.surface_create(1, 4, 4, 0, 0, 0).unwrap();
        e.surface_create(2, 8, 8, 0, 0, 0).unwrap();
        e.surface_bind(2).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 1, &s).kind, CompletionKind::Retired);
    let d = control(SubmissionKind::ContextDestroy, 7);
    assert_eq!(
        exec.answer(&d, &[]),
        completion(CompletionKind::Retired, 7, 0, 0)
    );
    // One destroy_context releases every surface; no per-surface destroys.
    let calls = &exec.backend().calls;
    assert_eq!(calls.last(), Some(&Call::DestroyContext { context: 7 }));
    assert_eq!(
        calls
            .iter()
            .filter(|c| matches!(c, Call::DestroyContext { .. }))
            .count(),
        1
    );
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, Call::DestroySurface { .. }))
    );
    // A fault also releases the context exactly once, and its later
    // destroy releases nothing more.
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run(&mut exec, 7, 1, &s).kind, CompletionKind::Retired);
    let bad = stream(7, |e| e.surface_bind(99).unwrap());
    assert_eq!(run(&mut exec, 7, 2, &bad).kind, CompletionKind::ContextLost);
    assert_eq!(
        exec.answer(&d, &[]),
        completion(CompletionKind::Retired, 7, 0, 0)
    );
    assert_eq!(
        exec.backend()
            .calls
            .iter()
            .filter(|c| matches!(c, Call::DestroyContext { .. }))
            .count(),
        1
    );
}

#[test]
fn sixty_fifth_surface_faults() {
    assert_eq!(MAX_SURFACES_PER_CONTEXT, 64);
    let mut exec = recording();
    create(&mut exec, 7);
    let fill = stream(7, |e| {
        for name in 1..=MAX_SURFACES_PER_CONTEXT as u32 {
            e.surface_create(name, 1, 1, 0, 0, 0).unwrap();
        }
    });
    assert_eq!(run(&mut exec, 7, 1, &fill).kind, CompletionKind::Retired);
    // Destroying one makes room for one more.
    let swap = stream(7, |e| {
        e.surface_destroy(1).unwrap();
        e.surface_create(1000, 1, 1, 0, 0, 0).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 2, &swap).kind, CompletionKind::Retired);
    let before = exec.backend().calls.len();
    let over = stream(7, |e| e.surface_create(1001, 1, 1, 0, 0, 0).unwrap());
    assert_eq!(
        run(&mut exec, 7, 3, &over),
        completion(CompletionKind::ContextLost, 7, 3, ENOSPC)
    );
    assert_eq!(
        exec.backend().calls[before..],
        [Call::DestroyContext { context: 7 }]
    );
    // The limit is per context.
    create(&mut exec, 8);
    let fill8 = stream(8, |e| {
        for name in 1..=MAX_SURFACES_PER_CONTEXT as u32 {
            e.surface_create(name, 1, 1, 0, 0, 0).unwrap();
        }
    });
    assert_eq!(run(&mut exec, 8, 4, &fill8).kind, CompletionKind::Retired);
}

#[test]
fn scissor_limits_clear() {
    let mut exec = recording();
    create(&mut exec, 7);
    let state = StateBlock {
        scissor_box: Some([1, 1, 2, 2]),
        scissor_test: Some(true),
        color_mask: Some([true, false, true, true]),
        stencil_mask: Some([0x0F, 0xF0]),
        ..StateBlock::default()
    };
    let s = stream(7, |e| {
        e.surface_create(1, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(1).unwrap();
        e.set_state(&state).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
        // Turning the test off later leaves the box as it was.
        e.set_state(&StateBlock {
            scissor_test: Some(false),
            dither: Some(false),
            ..StateBlock::default()
        })
        .unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
    });
    assert_eq!(
        run(&mut exec, 7, 1, &s),
        completion(CompletionKind::Retired, 7, 1, 0)
    );
    assert_eq!(
        exec.backend().calls[3..],
        [
            Call::Scissor {
                context: 7,
                x: 1,
                y: 1,
                w: 2,
                h: 2
            },
            Call::SetEnabled {
                context: 7,
                cap: backend::CAP_SCISSOR_TEST,
                on: true
            },
            Call::ColorMask {
                context: 7,
                rgba: [true, false, true, true]
            },
            Call::StencilMask {
                context: 7,
                front: 0x0F,
                back: 0xF0
            },
            Call::Clear {
                context: 7,
                mask: 0x4000
            },
            Call::SetEnabled {
                context: 7,
                cap: backend::CAP_SCISSOR_TEST,
                on: false
            },
            Call::SetEnabled {
                context: 7,
                cap: backend::CAP_DITHER,
                on: false
            },
            Call::Clear {
                context: 7,
                mask: 0x4000
            },
        ]
    );
    // A negative scissor size is refused before anything runs.
    let bad = stream(7, |e| {
        e.set_state(&StateBlock {
            scissor_box: Some([0, 0, -1, 2]),
            ..StateBlock::default()
        })
        .unwrap();
    });
    assert_faults_before_running(&bad, EINVAL);
}

#[test]
fn depth_clear_reads_back_via_stencil_free_path() {
    // A depth-only surface (config 2): depth is cleared with the color
    // buffer, and the color readback is unaffected by the depth buffer.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| {
        e.surface_create(1, 4, 4, 24, 0, 0).unwrap();
        e.surface_create(2, 4, 4, 24, 8, 0).unwrap();
        e.surface_bind(1).unwrap();
        e.set_state(&StateBlock {
            depth_mask: Some(true),
            clear_depth: Some(0.25),
            clear_stencil: Some(-3),
            ..StateBlock::default()
        })
        .unwrap();
        // A stencil clear of a surface without stencil is no error (GLES
        // 2.0 §4.2.3 clears only the buffers present).
        e.clear(CLEAR_COLOR_BIT | CLEAR_DEPTH_BIT | CLEAR_STENCIL_BIT)
            .unwrap();
        e.read_pixels(0, 0, 4, 4, 0x1401, 0).unwrap();
    });
    assert_eq!(
        run(&mut exec, 7, 1, &s),
        completion(CompletionKind::Retired, 7, 1, 0)
    );
    assert_eq!(
        exec.backend().calls[1..],
        [
            Call::CreateSurface {
                context: 7,
                surface: 1,
                width: 4,
                height: 4,
                depth_bits: 24,
                stencil_bits: 0,
                rgb: false,
            },
            Call::CreateSurface {
                context: 7,
                surface: 2,
                width: 4,
                height: 4,
                depth_bits: 24,
                stencil_bits: 8,
                rgb: false,
            },
            Call::BindSurface {
                context: 7,
                surface: 1
            },
            Call::DepthMask {
                context: 7,
                on: true
            },
            Call::ClearDepth {
                context: 7,
                depth: 0.25
            },
            Call::ClearStencil {
                context: 7,
                stencil: -3
            },
            Call::Clear {
                context: 7,
                mask: 0x4500
            },
            Call::ReadPixels {
                type_: tex::UNSIGNED_BYTE,
                context: 7,
                x: 0,
                y: 0,
                w: 4,
                h: 4,
                dst: target(1, 0, 64)
            },
        ]
    );
    // Only the three configs' depth and stencil sizes exist.
    for (depth, stencil) in [(16, 0), (0, 8), (24, 24), (32, 8)] {
        let bad = stream(7, |e| {
            e.surface_create(1, 4, 4, depth, stencil, 0).unwrap();
        });
        assert_faults_before_running(&bad, EINVAL);
    }
    // A clear depth outside [0, 1] (the driver clamps) is refused.
    for depth in [-0.5, 1.5, f32::NAN] {
        let bad = stream(7, |e| {
            e.set_state(&StateBlock {
                clear_depth: Some(depth),
                ..StateBlock::default()
            })
            .unwrap();
        });
        assert_faults_before_running(&bad, EINVAL);
    }
}

#[test]
fn renderer_below_the_driver_s_limits_refuses_contexts() {
    let mut backend = RecordingBackend::new();
    // Firefox on Apple GPUs reports points up to 64; one short of the
    // driver's value is not enough.
    backend
        .parameters
        .push(((kgpu_stream::limits::GL_ALIASED_POINT_SIZE_RANGE, 1), 63.0));
    let mut exec = Executor::new(backend);
    assert_eq!(
        create(&mut exec, 7),
        completion(CompletionKind::ContextLost, 7, 0, ENOTSUP)
    );
    // The context the backend accepted is released, and it stays lost.
    assert_eq!(
        exec.backend().calls,
        vec![
            Call::CreateContext { context: 7 },
            Call::DestroyContext { context: 7 },
        ]
    );
    assert_eq!(
        run(&mut exec, 7, 1, &clear_and_read(7)),
        completion(CompletionKind::ContextLost, 7, 1, EIO)
    );
    // Every later context is refused the same way.
    assert_eq!(
        create(&mut exec, 8),
        completion(CompletionKind::ContextLost, 8, 0, ENOTSUP)
    );
}

#[test]
fn es3_limits_refuse_only_the_contexts_that_ask_for_them() {
    // WebGL 2's own fragment minimum serves OpenGL ES 2.0 but is two
    // vectors short of what an ES 3.0 context needs: a context that asks
    // for ES 3.0's limits faults with ENOTSUP, named once, and the
    // renderer keeps serving the rest.
    let mut backend = RecordingBackend::new();
    backend.parameters.push(((kgpu_stream::limits::GL_MAX_FRAGMENT_UNIFORM_VECTORS, 0), 224.0));
    let mut exec = Executor::new(backend);
    assert_eq!(create(&mut exec, 7), completion(CompletionKind::ContextReady, 7, 0, 0));
    let es3 = stream(7, |e| e.command(&Command::RequireEs3Limits).unwrap());
    assert_eq!(run(&mut exec, 7, 1, &es3), completion(CompletionKind::ContextLost, 7, 1, ENOTSUP));
    let below = "kgpu: the renderer is below OpenGL ES 3.0 limit 0x8dfd[0] (has 224); it serves OpenGL ES 2.0 only";
    assert_eq!(exec.backend().diags.iter().filter(|d| d.as_str() == below).count(), 1);
    assert_eq!(create(&mut exec, 8), completion(CompletionKind::ContextReady, 8, 0, 0));
    assert_eq!(run(&mut exec, 8, 1, &clear_and_read(8)), completion(CompletionKind::Retired, 8, 1, 0));
    assert_eq!(create(&mut exec, 9), completion(CompletionKind::ContextReady, 9, 0, 0));
    let es3 = stream(9, |e| e.command(&Command::RequireEs3Limits).unwrap());
    assert_eq!(run(&mut exec, 9, 1, &es3), completion(CompletionKind::ContextLost, 9, 1, ENOTSUP));
    assert_eq!(exec.backend().diags.iter().filter(|d| d.as_str() == below).count(), 1);

    // A renderer that meets them is asked once.
    let mut exec = recording();
    create(&mut exec, 7);
    let queried = exec.backend().parameter_queries;
    let es3 = stream(7, |e| e.command(&Command::RequireEs3Limits).unwrap());
    assert_eq!(run(&mut exec, 7, 1, &es3), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(run(&mut exec, 7, 2, &es3), completion(CompletionKind::Retired, 7, 2, 0));
    assert_eq!(exec.backend().parameter_queries, queried + kgpu_stream::REQUIRED_LIMITS_ES3.len());

    // A version 23 stream cannot ask: the record is newer than it.
    let mut old = stream(7, |e| e.command(&Command::RequireEs3Limits).unwrap());
    old[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
    assert_faults_before_running(&old, EPROTO);
}

#[test]
fn limits_are_checked_once_per_renderer() {
    let mut exec = recording();
    create(&mut exec, 7);
    let queried = exec.backend().parameter_queries;
    assert_eq!(queried, kgpu_stream::REQUIRED_LIMITS.len());
    create(&mut exec, 8);
    assert_eq!(exec.backend().parameter_queries, queried);
}

#[test]
fn reserved_payload_bytes_fault_with_eproto() {
    // A record whose layout reserves a byte the producer set decodes to no
    // command: the stream is malformed, so the context faults with EPROTO
    // before anything runs. The `SurfaceCreate` byte after the format
    // (stream version 18), and a `SetState` value byte of a field that is
    // not present. A format other than RGBA8 or RGB8 is EINVAL.
    let payload = STREAM_HEADER_SIZE + RECORD_HEADER_SIZE;
    let mut surface = stream(7, |e| e.surface_create(1, 4, 4, 0, 0, 0).unwrap());
    surface[payload + 15] = 1;
    assert_faults_before_running(&surface, EPROTO);
    let unknown_format = stream(7, |e| e.surface_create(1, 4, 4, 0, 0, 2).unwrap());
    assert_faults_before_running(&unknown_format, EINVAL);
    let mut state = stream(7, |e| {
        e.set_state(&StateBlock {
            dither: Some(true),
            ..StateBlock::default()
        })
        .unwrap()
    });
    // The scissor box's first byte; the block sets no scissor box.
    state[payload + 4] = 1;
    assert_faults_before_running(&state, EPROTO);
}

// ---------------------------------------------------------------------
// Textures (stream version 4).

use kgpu_stream::{TextureCopy, TextureImage, TextureSubImage, tex};

fn image(texture: u32, face: u32, width: i32, height: i32, buffer: u32) -> TextureImage {
    TextureImage {
        texture,
        face,
        level: 0,
        internalformat: tex::RGB,
        width,
        height,
        format: tex::RGB,
        type_: tex::UNSIGNED_BYTE,
        buffer,
        buffer_offset: 0,
    }
}

/// Submit `s` for context 7 with `buffers` and return the completion.
fn run_with(
    exec: &mut Executor<RecordingBackend>,
    seqno: u64,
    s: &[u8],
    buffers: &[(u32, &[Extent])],
) -> Completion {
    exec.answer(&submit(7, seqno, s.len(), buffers), s)
}

#[test]
fn texture_upload_reads_src_once() {
    // A 3x5 RGB upload is 45 tight bytes. The backend is handed exactly
    // the extents that hold them, once: the shell copies each byte once.
    let mut exec = recording();
    create(&mut exec, 7);
    let src = [ext(0x3000, 40), ext(0x9000, 64)];
    let s = stream(7, |e| {
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        e.texture_image(&image(5, tex::TEXTURE_2D, 3, 5, 0)).unwrap();
        e.texture_image(&TextureImage { level: 1, width: 1, height: 2, ..image(5, tex::TEXTURE_2D, 0, 0, tex::NO_BUFFER) })
            .unwrap();
    });
    assert_eq!(
        run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]),
        completion(CompletionKind::Retired, 7, 1, 0)
    );
    assert_eq!(
        exec.backend().calls[1..],
        [
            Call::CreateTexture { context: 7, texture: 5, target: tex::TEXTURE_2D },
            Call::TextureImage {
                context: 7,
                image: image(5, tex::TEXTURE_2D, 3, 5, 0),
                src: Some(vec![ext(0x3000, 40), ext(0x9000, 5)]),
            },
            Call::TextureImage {
                context: 7,
                image: TextureImage { level: 1, width: 1, height: 2, ..image(5, tex::TEXTURE_2D, 0, 0, tex::NO_BUFFER) },
                src: None,
            },
        ]
    );
    // A source the stream says is shorter than the image faults, as does
    // one the submission may only write.
    let short = [ext(0x3000, 44)];
    let s = stream(7, |e| {
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        e.texture_image(&image(5, tex::TEXTURE_2D, 3, 5, 0)).unwrap();
    });
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(
        run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &short)]),
        completion(CompletionKind::ContextLost, 7, 1, EINVAL)
    );
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(
        run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_WRITE, &src)]),
        completion(CompletionKind::ContextLost, 7, 1, EINVAL)
    );
    // Nothing ran before either fault.
    assert_eq!(exec.backend().calls, [Call::CreateContext { context: 7 }, Call::DestroyContext { context: 7 }]);
}

#[test]
fn texture_image_size_above_limit_faults() {
    let max = kgpu_stream::limits::MAX_TEXTURE_SIZE;
    let faults = |t: TextureImage, target: u32| {
        let s = stream(7, |e| {
            e.texture_create(1, target).unwrap();
            e.texture_image(&t).unwrap();
        });
        assert_faults_before_running(&s, EINVAL);
    };
    let none = tex::NO_BUFFER;
    faults(image(1, tex::TEXTURE_2D, max + 1, 1, none), tex::TEXTURE_2D);
    faults(image(1, tex::TEXTURE_2D, 1, max + 1, none), tex::TEXTURE_2D);
    faults(TextureImage { level: 1, ..image(1, tex::TEXTURE_2D, max / 2 + 1, 1, none) }, tex::TEXTURE_2D);
    faults(TextureImage { level: 13, ..image(1, tex::TEXTURE_2D, 1, 1, none) }, tex::TEXTURE_2D);
    faults(TextureImage { level: -1, ..image(1, tex::TEXTURE_2D, 1, 1, none) }, tex::TEXTURE_2D);
    faults(image(1, tex::TEXTURE_2D, -1, 1, none), tex::TEXTURE_2D);
    // A cube face must be square, and a face of a 2D texture is wrong.
    faults(image(1, tex::CUBE_MAP_POSITIVE_X, 4, 2, none), tex::TEXTURE_CUBE_MAP);
    faults(image(1, tex::TEXTURE_2D, 4, 4, none), tex::TEXTURE_CUBE_MAP);
    faults(image(1, tex::CUBE_MAP_POSITIVE_X, 4, 4, none), tex::TEXTURE_2D);
    // Formats: internal format = format, and a Table 3.4 pair.
    faults(TextureImage { internalformat: tex::RGBA, ..image(1, tex::TEXTURE_2D, 1, 1, none) }, tex::TEXTURE_2D);
    faults(TextureImage { type_: tex::UNSIGNED_SHORT_4_4_4_4, ..image(1, tex::TEXTURE_2D, 1, 1, none) }, tex::TEXTURE_2D);
    // The largest allowed image is accepted.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| {
        e.texture_create(1, tex::TEXTURE_2D).unwrap();
        e.texture_image(&image(1, tex::TEXTURE_2D, max, max, none)).unwrap();
        e.texture_image(&TextureImage { level: 12, ..image(1, tex::TEXTURE_2D, 1, 1, none) }).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
}

#[test]
fn texture_names_follow_the_context_table() {
    // An unknown name, a duplicate, name 0 and a bad target each fault.
    let none = tex::NO_BUFFER;
    assert_faults_before_running(&stream(7, |e| e.texture_image(&image(1, tex::TEXTURE_2D, 1, 1, none)).unwrap()), ENOENT);
    assert_faults_before_running(&stream(7, |e| e.texture_destroy(1).unwrap()), ENOENT);
    assert_faults_before_running(
        &stream(7, |e| {
            e.texture_create(1, tex::TEXTURE_2D).unwrap();
            e.texture_create(1, tex::TEXTURE_2D).unwrap();
        }),
        EEXIST,
    );
    assert_faults_before_running(&stream(7, |e| e.texture_create(0, tex::TEXTURE_2D).unwrap()), EINVAL);
    assert_faults_before_running(&stream(7, |e| e.texture_create(1, tex::CUBE_MAP_POSITIVE_X).unwrap()), EINVAL);
    assert_faults_before_running(
        &stream(7, |e| {
            e.texture_create(1, tex::TEXTURE_2D).unwrap();
            e.texture_param(1, tex::TEXTURE_MAG_FILTER, tex::NEAREST_MIPMAP_LINEAR).unwrap();
        }),
        EINVAL,
    );
    // A copy reads the bound surface, so it needs one.
    assert_faults_before_running(
        &stream(7, |e| {
            e.texture_create(1, tex::TEXTURE_2D).unwrap();
            e.texture_copy(&TextureCopy {
                texture: 1,
                face: tex::TEXTURE_2D,
                level: 0,
                internalformat: tex::RGBA,
                x: 0,
                y: 0,
                width: 1,
                height: 1,
                flip_y: false,
            })
            .unwrap();
        }),
        EINVAL,
    );
    // The table persists across streams, and dies with a destroy.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| e.texture_create(1, tex::TEXTURE_CUBE_MAP).unwrap());
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let s = stream(7, |e| {
        e.texture_param(1, tex::TEXTURE_WRAP_S, tex::CLAMP_TO_EDGE).unwrap();
        e.texture_sub_image(&TextureSubImage {
            texture: 1,
            face: tex::CUBE_MAP_NEGATIVE_Z,
            level: 0,
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            format: tex::ALPHA,
            type_: tex::UNSIGNED_BYTE,
            buffer: 0,
            buffer_offset: 0,
        })
        .unwrap();
        e.generate_mipmap(1).unwrap();
        e.texture_destroy(1).unwrap();
    });
    let src = [ext(0x3000, 1)];
    assert_eq!(run_with(&mut exec, 2, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 2, 0));
    let s = stream(7, |e| e.generate_mipmap(1).unwrap());
    assert_eq!(run(&mut exec, 7, 3, &s), completion(CompletionKind::ContextLost, 7, 3, ENOENT));
}

#[test]
fn texture_regions_and_copies_past_the_limits_fault() {
    use kgpu_stream::TextureCopySub;
    let max = kgpu_stream::limits::MAX_TEXTURE_SIZE;
    // Every stream first makes 2D texture 1 and cube map 2, and binds a
    // surface for the copies; the source holds far more than any region.
    let src = [ext(0x3000, 1 << 20)];
    let outcome = |last: &dyn Fn(&mut Encoder<'_>)| {
        let s = stream(7, |e| {
            e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
            e.surface_bind(SURFACE).unwrap();
            e.texture_create(1, tex::TEXTURE_2D).unwrap();
            e.texture_create(2, tex::TEXTURE_CUBE_MAP).unwrap();
            last(e);
        });
        let mut exec = recording();
        create(&mut exec, 7);
        let done = run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]);
        (done, exec.backend().calls.len())
    };
    let sub = |level, x, y, width, height| TextureSubImage {
        texture: 1, face: tex::TEXTURE_2D, level, x, y, width, height, format: tex::ALPHA, type_: tex::UNSIGNED_BYTE,
        buffer: 0,
        buffer_offset: 0,
    };
    let copy = |face, level, width, height| TextureCopy {
        texture: if face == tex::TEXTURE_2D { 1 } else { 2 }, face, level, internalformat: tex::RGBA, x: 0, y: 0,
        width, height, flip_y: false,
    };
    let copy_sub = |level, xoffset, yoffset, width, height| TextureCopySub {
        texture: 1, face: tex::TEXTURE_2D, level, xoffset, yoffset, x: 0, y: 0, width, height, format: tex::RGBA,
        type_: tex::UNSIGNED_BYTE, source_format: tex::RGBA, source_type: tex::UNSIGNED_BYTE, flip_y: false,
    };
    let pairs = |format, type_, source_format, source_type| TextureCopySub {
        format, type_, source_format, source_type, ..copy_sub(0, 0, 0, 1, 1)
    };
    let faulted = (completion(CompletionKind::ContextLost, 7, 1, EINVAL), 2);
    let cases: Vec<(&str, Box<dyn Fn(&mut Encoder<'_>)>)> = vec![
        ("sub-image past the last level", Box::new(move |e| e.texture_sub_image(&sub(13, 0, 0, 1, 1)).unwrap())),
        ("sub-image past level 1's size", Box::new(move |e| e.texture_sub_image(&sub(1, max / 2 - 1, 0, 2, 1)).unwrap())),
        ("sub-image negative x", Box::new(move |e| e.texture_sub_image(&sub(0, -1, 0, 1, 1)).unwrap())),
        ("sub-image negative y", Box::new(move |e| e.texture_sub_image(&sub(0, 0, -1, 1, 1)).unwrap())),
        ("sub-image negative width", Box::new(move |e| e.texture_sub_image(&sub(0, 0, 0, -1, 1)).unwrap())),
        ("sub-image negative height", Box::new(move |e| e.texture_sub_image(&sub(0, 0, 0, 1, -1)).unwrap())),
        ("copy past the last level", Box::new(move |e| e.texture_copy(&copy(tex::TEXTURE_2D, 13, 1, 1)).unwrap())),
        ("copy wider than the maximum", Box::new(move |e| e.texture_copy(&copy(tex::TEXTURE_2D, 0, max + 1, 1)).unwrap())),
        ("copy taller than level 1's", Box::new(move |e| e.texture_copy(&copy(tex::TEXTURE_2D, 1, 1, max / 2 + 1)).unwrap())),
        ("copy negative width", Box::new(move |e| e.texture_copy(&copy(tex::TEXTURE_2D, 0, -1, 1)).unwrap())),
        ("copy negative height", Box::new(move |e| e.texture_copy(&copy(tex::TEXTURE_2D, 0, 1, -1)).unwrap())),
        ("non-square cube copy", Box::new(move |e| e.texture_copy(&copy(tex::CUBE_MAP_POSITIVE_X, 0, 4, 2)).unwrap())),
        ("copy-sub past the last level", Box::new(move |e| e.texture_copy_sub(&copy_sub(13, 0, 0, 1, 1)).unwrap())),
        ("copy-sub past level 2's size", Box::new(move |e| e.texture_copy_sub(&copy_sub(2, max / 4 - 1, 0, 2, 1)).unwrap())),
        ("copy-sub negative xoffset", Box::new(move |e| e.texture_copy_sub(&copy_sub(0, -1, 0, 1, 1)).unwrap())),
        ("copy-sub negative yoffset", Box::new(move |e| e.texture_copy_sub(&copy_sub(0, 0, -1, 1, 1)).unwrap())),
        ("copy-sub negative width", Box::new(move |e| e.texture_copy_sub(&copy_sub(0, 0, 0, -1, 1)).unwrap())),
        ("copy-sub negative height", Box::new(move |e| e.texture_copy_sub(&copy_sub(0, 0, 0, 1, -1)).unwrap())),
        ("copy-sub into a bad pair", Box::new(move |e| {
            e.texture_copy_sub(&pairs(tex::RGB, tex::UNSIGNED_SHORT_4_4_4_4, tex::RGBA, tex::UNSIGNED_BYTE)).unwrap()
        })),
        ("copy-sub from a bad pair", Box::new(move |e| {
            e.texture_copy_sub(&pairs(tex::RGBA, tex::UNSIGNED_BYTE, tex::RGBA, tex::UNSIGNED_SHORT_5_6_5)).unwrap()
        })),
        ("copy-sub from a luminance buffer", Box::new(move |e| {
            e.texture_copy_sub(&pairs(tex::LUMINANCE, tex::UNSIGNED_BYTE, tex::LUMINANCE, tex::UNSIGNED_BYTE)).unwrap()
        })),
        ("copy-sub into half floats", Box::new(move |e| {
            e.texture_copy_sub(&pairs(tex::RGBA, tex::HALF_FLOAT_OES, tex::RGBA, tex::UNSIGNED_BYTE)).unwrap()
        })),
        ("copy-sub from half floats", Box::new(move |e| {
            e.texture_copy_sub(&pairs(tex::RGBA, tex::UNSIGNED_BYTE, tex::RGBA, tex::HALF_FLOAT_OES)).unwrap()
        })),
    ];
    for (what, last) in &cases {
        assert_eq!(outcome(last.as_ref()), faulted, "{what}: faults before anything runs");
    }
    // The same commands at the limits run.
    let retired = completion(CompletionKind::Retired, 7, 1, 0);
    let fits: Vec<Box<dyn Fn(&mut Encoder<'_>)>> = vec![
        Box::new(move |e| e.texture_sub_image(&sub(12, 0, 0, 1, 1)).unwrap()),
        Box::new(move |e| e.texture_sub_image(&sub(1, max / 2 - 2, 0, 2, 1)).unwrap()),
        Box::new(move |e| e.texture_copy(&copy(tex::TEXTURE_2D, 0, max, 1)).unwrap()),
        Box::new(move |e| e.texture_copy(&copy(tex::CUBE_MAP_POSITIVE_X, 0, 4, 4)).unwrap()),
        Box::new(move |e| e.texture_copy_sub(&copy_sub(2, max / 4 - 2, 0, 2, 1)).unwrap()),
    ];
    for last in &fits {
        assert_eq!(outcome(last.as_ref()).0, retired);
    }
}

#[test]
fn a_refused_texture_parameter_faults_its_stream() {
    // The backend's refusal of a parameter faults the context with its
    // errno, as for every texture command that can fail.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| {
        e.texture_create(1, tex::TEXTURE_2D).unwrap();
        e.texture_param(1, tex::TEXTURE_WRAP_S, tex::CLAMP_TO_EDGE).unwrap();
    });
    exec.backend_mut().texture_param_result = Err(EIO);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::ContextLost, 7, 1, EIO));
}

// ---------------------------------------------------------------------
// Buffer objects (stream version 5).

use kgpu_stream::buf;

#[test]
fn buffer_data_reads_src_once() {
    // A 45-byte upload over two extents: the backend is handed exactly the
    // extents that hold it, once, and the record's size.
    let mut exec = recording();
    create(&mut exec, 7);
    let src = [ext(0x3000, 40), ext(0x9000, 64)];
    let s = stream(7, |e| {
        e.command(&Command::BufferCreate { buffer: 4 }).unwrap();
        e.command(&Command::BufferData { buffer: 4, size: 45, usage: buf::STATIC_DRAW, src: 0, target: buf::ARRAY_BUFFER, src_offset: 0 }).unwrap();
        e.command(&Command::BufferSubData { buffer: 4, offset: 40, size: 5, src: 0, src_offset: 0 }).unwrap();
        // No source: zero-filled storage of the size, here 0 bytes.
        e.command(&Command::BufferData { buffer: 4, size: 0, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 }).unwrap();
        e.command(&Command::BufferDestroy { buffer: 4 }).unwrap();
    });
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 1, 0));
    let other = Twin::Other;
    assert_eq!(
        exec.backend().calls[1..],
        [
            Call::CreateBuffer { context: 7, buffer: 4, twin: other },
            Call::BufferData { context: 7, buffer: 4, twin: other, size: 45, usage: buf::STATIC_DRAW, src: Some(vec![ext(0x3000, 40), ext(0x9000, 5)]) },
            Call::BufferSubData { context: 7, buffer: 4, twin: other, offset: 40, src: vec![ext(0x3000, 5)] },
            Call::BufferData { context: 7, buffer: 4, twin: other, size: 0, usage: buf::STREAM_DRAW, src: None },
            Call::DestroyBuffer { context: 7, buffer: 4, twin: other },
        ]
    );
    // A source shorter than the size, or one the submission may only
    // write, faults before anything runs.
    let s = stream(7, |e| {
        e.command(&Command::BufferCreate { buffer: 4 }).unwrap();
        e.command(&Command::BufferData { buffer: 4, size: 45, usage: buf::STATIC_DRAW, src: 0, target: buf::ARRAY_BUFFER, src_offset: 0 }).unwrap();
    });
    for (access, extents) in [(KGPU_ACCESS_READ, &[ext(0x3000, 44)][..]), (KGPU_ACCESS_WRITE, &src[..])] {
        let mut exec = recording();
        create(&mut exec, 7);
        assert_eq!(run_with(&mut exec, 1, &s, &[(access, extents)]), completion(CompletionKind::ContextLost, 7, 1, EINVAL));
        assert_eq!(exec.backend().calls, [Call::CreateContext { context: 7 }, Call::DestroyContext { context: 7 }]);
    }
    // A source index past the table faults too.
    let s = stream(7, |e| {
        e.command(&Command::BufferCreate { buffer: 4 }).unwrap();
        e.command(&Command::BufferData { buffer: 4, size: 1, usage: buf::STATIC_DRAW, src: 1, target: buf::ARRAY_BUFFER, src_offset: 0 }).unwrap();
    });
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::ContextLost, 7, 1, EINVAL));
}

#[test]
fn uploads_read_their_source_at_its_offset_in_the_entry() {
    // Stream version 20 (slice review S1): one staging arena entry over
    // two extents carries several uploads, each at its offset; the backend
    // is handed exactly the extents under each, across the extent seam.
    let mut exec = recording();
    create(&mut exec, 7);
    let arena = [ext(0x3000, 40), ext(0x9000, 64)];
    let image = TextureImage { buffer: 0, buffer_offset: 36, ..image(5, tex::TEXTURE_2D, 2, 1, 0) };
    let sub = TextureSubImage {
        texture: 5, face: tex::TEXTURE_2D, level: 0, x: 0, y: 0, width: 1, height: 1, format: tex::RGBA,
        type_: tex::UNSIGNED_BYTE, buffer: 0, buffer_offset: 100,
    };
    let s = stream(7, |e| {
        e.command(&Command::BufferCreate { buffer: 4 }).unwrap();
        e.command(&Command::BufferData { buffer: 4, size: 8, usage: buf::STATIC_DRAW, src: 0, target: buf::ARRAY_BUFFER, src_offset: 4 }).unwrap();
        e.command(&Command::BufferSubData { buffer: 4, offset: 2, size: 6, src: 0, src_offset: 40 }).unwrap();
        e.command(&Command::TextureCreate { texture: 5, target: tex::TEXTURE_2D }).unwrap();
        e.command(&Command::TextureImage(image)).unwrap();
        e.command(&Command::TextureSubImage(sub)).unwrap();
    });
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &arena)]), completion(CompletionKind::Retired, 7, 1, 0));
    let other = Twin::Other;
    let calls: Vec<_> = exec.backend().calls.iter().filter(|c| matches!(c,
        Call::BufferData { .. } | Call::BufferSubData { .. } | Call::TextureImage { .. } | Call::TextureSubImage { .. })).cloned().collect();
    assert_eq!(calls, [
        Call::BufferData { context: 7, buffer: 4, twin: other, size: 8, usage: buf::STATIC_DRAW, src: Some(vec![ext(0x3004, 8)]) },
        Call::BufferSubData { context: 7, buffer: 4, twin: other, offset: 2, src: vec![ext(0x9000, 6)] },
        Call::TextureImage { context: 7, image, src: Some(vec![ext(0x3024, 4), ext(0x9000, 2)]) },
        Call::TextureSubImage { context: 7, image: sub, src: vec![ext(0x903c, 4)] },
    ]);
    // A source running past the entry's end, or an offset on a record
    // with no source, faults before anything runs.
    for command in [
        Command::BufferSubData { buffer: 4, offset: 0, size: 8, src: 0, src_offset: 97 },
        Command::BufferData { buffer: 4, size: 8, usage: buf::STATIC_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 4 },
    ] {
        let s = stream(7, |e| {
            e.command(&Command::BufferCreate { buffer: 4 }).unwrap();
            e.command(&Command::BufferData { buffer: 4, size: 8, usage: buf::STATIC_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 }).unwrap();
            e.command(&command).unwrap();
        });
        let mut exec = recording();
        create(&mut exec, 7);
        assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &arena)]), completion(CompletionKind::ContextLost, 7, 1, EINVAL), "{command:?}");
        assert_eq!(exec.backend().calls, [Call::CreateContext { context: 7 }, Call::DestroyContext { context: 7 }]);
    }
}

#[test]
fn a_stream_of_more_than_max_records_faults_before_running() {
    // Stream version 20 (slice review S1): the plan of a stream must fit
    // executor memory, so a stream holds at most MAX_RECORDS records.
    let records = |n: u32| {
        let mut out = vec![0u8; STREAM_HEADER_SIZE + n as usize * (RECORD_HEADER_SIZE + 16)];
        let mut e = Encoder::new(&mut out, 7);
        for _ in 0..n {
            e.command(&Command::ClearColor { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }).unwrap();
        }
        let len = e.finish().unwrap();
        out.truncate(len);
        out
    };
    let max = kgpu_stream::MAX_RECORDS;
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run_with(&mut exec, 1, &records(max), &[]), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(run_with(&mut exec, 2, &records(max + 1), &[]), completion(CompletionKind::ContextLost, 7, 2, EPROTO));
    // The diagnostic names the cause: the crossing bench's 20,001-record
    // stream met exactly this (Task 5 review m2).
    assert_eq!(exec.backend().diags, vec![std::format!(
        "kgpu: context 7 seqno 2 refused its stream before running: the stream has more records than MAX_RECORDS: EPROTO"
    )]);
}

#[test]
fn refused_stream_names_length_extents_and_validation() {
    // Task 5 review m2: the plan-time causes refused_stream_names_its_cause
    // does not reach. A stream past KGPU_MAX_STREAM; stream extents that
    // describe another length; a record that decodes but is refused.
    let diag = |exec: &Executor<RecordingBackend>| exec.backend().diags.clone();
    let line = |cause: &str| vec![std::format!("kgpu: context 7 seqno 1 refused its stream before running: {cause}")];

    let mut exec = recording();
    create(&mut exec, 7);
    let long = vec![0u8; KGPU_MAX_STREAM as usize + 4];
    assert_eq!(run_with(&mut exec, 1, &long, &[]), completion(CompletionKind::ContextLost, 7, 1, EPROTO));
    assert_eq!(diag(&exec), line("the stream is longer than KGPU_MAX_STREAM: EPROTO"));

    let s = clear_and_read(7);
    let dst = [ext(0x2000, 64)];
    let mut exec = recording();
    create(&mut exec, 7);
    let r = submit(7, 1, s.len() + 4, &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(exec.answer(&r, &s), completion(CompletionKind::ContextLost, 7, 1, EPROTO));
    assert_eq!(diag(&exec), line("the stream extents do not add up to the stream's length: EPROTO"));

    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| e.surface_bind(9).unwrap());
    let status = run_with(&mut exec, 1, &s, &[]);
    assert_eq!(status.kind, CompletionKind::ContextLost);
    assert_eq!(status, completion(CompletionKind::ContextLost, 7, 1, ENOENT));
    assert_eq!(diag(&exec), line("record 0 was refused: ENOENT"));
}

#[test]
fn a_pending_webgl_refusal_is_the_one_diagnostic() {
    // Task 5 review m4: a refused stream in a context whose open run
    // already holds a WebGL refusal faults with that refusal, so only its
    // line is said, not the stream's.
    let mut exec = recording();
    create(&mut exec, 1);
    exec.backend_mut().raise_on = Some(|call| match call {
        Call::Clear { context: 1, .. } => Some(GL_INVALID_OPERATION),
        _ => None,
    });
    let a = first_clear(1);
    handle(&mut exec, &submit(1, 10, a.len(), &[]), &a);
    let mut bad = clear_again(1);
    bad[4] = 0;
    assert_eq!(handle(&mut exec, &submit(1, 11, bad.len(), &[]), &bad),
        vec![completion(CompletionKind::ContextLost, 1, 11, EPROTO)]);
    let diags = &exec.backend().diags;
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert!(diags[0].starts_with("kgpu: context 1 refused a call in seqno 10..11"), "{diags:?}");
}

#[test]
fn buffer_sub_data_out_of_range_faults() {
    let src = [ext(0x3000, 64)];
    let outcome = |offset: u32, size: u32| {
        let s = stream(7, |e| {
            e.command(&Command::BufferCreate { buffer: 1 }).unwrap();
            e.command(&Command::BufferData { buffer: 1, size: 10, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 }).unwrap();
            e.command(&Command::BufferSubData { buffer: 1, offset, size, src: 0, src_offset: 0 }).unwrap();
        });
        let mut exec = recording();
        create(&mut exec, 7);
        (run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), exec.backend().calls.len())
    };
    let faulted = (completion(CompletionKind::ContextLost, 7, 1, EINVAL), 2);
    for (offset, size) in [(15, 1), (1, 15), (8, 8), (10, 1), (u32::MAX, 2), (2, u32::MAX)] {
        assert_eq!(outcome(offset, size), faulted, "offset {offset} size {size}");
    }
    for (offset, size) in [(0, 10), (9, 1), (10, 0), (4, 4)] {
        assert_eq!(outcome(offset, size).0, completion(CompletionKind::Retired, 7, 1, 0), "offset {offset} size {size}");
    }
    // The size the executor checks against is the one the latest
    // BufferData gave, across streams.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| {
        e.command(&Command::BufferCreate { buffer: 1 }).unwrap();
        e.command(&Command::BufferData { buffer: 1, size: 10, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 }).unwrap();
        e.command(&Command::BufferData { buffer: 1, size: 4, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 }).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let s = stream(7, |e| e.command(&Command::BufferSubData { buffer: 1, offset: 2, size: 4, src: 0, src_offset: 0 }).unwrap());
    assert_eq!(run_with(&mut exec, 2, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::ContextLost, 7, 2, EINVAL));
}

#[test]
fn buffer_names_usages_and_sizes_follow_the_table() {
    let none = buf::NO_SOURCE;
    let data = |buffer, size, usage| Command::BufferData { buffer, size, usage, src: none, target: buf::ARRAY_BUFFER, src_offset: 0 };
    let faults = |commands: &[Command], status| {
        assert_faults_before_running(&stream(7, |e| commands.iter().for_each(|c| e.command(c).unwrap())), status);
    };
    faults(&[data(1, 1, buf::STATIC_DRAW)], ENOENT);
    faults(&[Command::BufferDestroy { buffer: 1 }], ENOENT);
    // (`run` gives a WRITE buffer, which no source may be; this one reads.)
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| e.command(&Command::BufferSubData { buffer: 1, offset: 0, size: 0, src: 0, src_offset: 0 }).unwrap());
    let src = [ext(0x3000, 1)];
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::ContextLost, 7, 1, ENOENT));
    faults(&[Command::BufferCreate { buffer: 1 }, Command::BufferCreate { buffer: 1 }], EEXIST);
    faults(&[Command::BufferCreate { buffer: 0 }], EINVAL);
    // A usage neither GLES 2.0 nor ES 3.0 has, and a store past MAX_SIZE.
    faults(&[Command::BufferCreate { buffer: 1 }, data(1, 1, 0x88E3)], EINVAL);
    faults(&[Command::BufferCreate { buffer: 1 }, data(1, buf::MAX_SIZE + 1, buf::STATIC_DRAW)], EINVAL);
    // The largest store runs, and a destroyed name is unknown again.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| {
        e.command(&Command::BufferCreate { buffer: 1 }).unwrap();
        e.command(&data(1, buf::MAX_SIZE, buf::DYNAMIC_DRAW)).unwrap();
        e.command(&Command::BufferDestroy { buffer: 1 }).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let s = stream(7, |e| e.command(&data(1, 1, buf::STATIC_DRAW)).unwrap());
    assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::ContextLost, 7, 2, ENOENT));
}

#[test]
fn a_refused_buffer_upload_faults_its_stream() {
    let mut exec = recording();
    create(&mut exec, 7);
    exec.backend_mut().buffer_data_result = Err(EIO);
    let s = stream(7, |e| {
        e.command(&Command::BufferCreate { buffer: 1 }).unwrap();
        e.command(&Command::BufferData { buffer: 1, size: 1, usage: buf::STATIC_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 }).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::ContextLost, 7, 1, EIO));
}

fn attach(framebuffer: u32, attachment: u32, kind: u32, name: u32, target: u32) -> Command {
    Command::FramebufferAttach(kgpu_stream::FramebufferAttach { framebuffer, attachment, kind, name, target, level: 0 })
}

fn rb_create(renderbuffer: u32) -> Command {
    Command::RenderbufferCreate { renderbuffer }
}

fn rb_storage(renderbuffer: u32, internalformat: u32, width: i32, height: i32) -> Command {
    Command::RenderbufferStorage { renderbuffer, internalformat, width, height }
}

fn encode(commands: &[Command]) -> Vec<u8> {
    stream(7, |e| commands.iter().for_each(|c| e.command(c).unwrap()))
}

#[test]
fn framebuffer_texels_reach_the_backend_as_color_or_as_depth_and_stencil() {
    use kgpu_stream::FramebufferTexels;
    let surface = Command::SurfaceCreate { surface: 5, width: 2, height: 2, depth_bits: 24, stencil_bits: 8, format: 0 };
    let color = FramebufferTexels {
        framebuffer: 1, format: tex::RGBA, type_: tex::UNSIGNED_BYTE, width: 2, height: 1, buffer: 0, buffer_offset: 4,
    };
    let both = FramebufferTexels { framebuffer: 0, format: tex::DEPTH_STENCIL, type_: tex::UNSIGNED_INT_24_8, ..color };
    let depth = FramebufferTexels { format: tex::DEPTH_COMPONENT, type_: tex::UNSIGNED_SHORT, height: 2, ..both };
    let stencil = FramebufferTexels { format: tex::STENCIL_INDEX, type_: tex::UNSIGNED_BYTE, ..both };
    let mut exec = recording();
    create(&mut exec, 7);
    let guest = &mut exec.backend_mut().guest;
    guest.resize(0x4000, 0);
    guest[0x3004..0x3008].copy_from_slice(&0xFFFF_FF5Au32.to_le_bytes());
    guest[0x3008..0x300C].copy_from_slice(&0x0000_0007u32.to_le_bytes());
    let s = encode(&[
        surface,
        Command::SurfaceBind { surface: 5 },
        Command::FramebufferCreate { framebuffer: 1 },
        Command::FramebufferTexels(color),
        Command::FramebufferTexels(both),
        Command::FramebufferTexels(depth),
        Command::FramebufferTexels(stencil),
    ]);
    let src = [ext(0x3000, 12)];
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 1, 0));
    let texels: Vec<&Call> = exec
        .backend()
        .calls
        .iter()
        .filter(|call| matches!(call, Call::FramebufferColor { .. } | Call::FramebufferDepthStencil { .. }))
        .collect();
    // The color goes to the backend where it lies. The executor splits
    // each texel of depth, and a type that has no stencil writes none. A
    // texel of stencil alone is one byte, and writes no depth.
    let depths = Some(vec![65370.0 / 65535.0, 1.0, 7.0 / 65535.0, 0.0]);
    assert_eq!(texels, [
        &Call::FramebufferColor { context: 7, framebuffer: 1, size: [2, 1], src: vec![ext(0x3004, 8)] },
        &Call::FramebufferDepthStencil {
            context: 7, framebuffer: 0, rect: [0, 0, 2, 1], depth: Some(vec![1.0, 0.0]), stencil: Some(vec![0x5A, 0x07]),
        },
        &Call::FramebufferDepthStencil { context: 7, framebuffer: 0, rect: [0, 0, 2, 2], depth: depths, stencil: None },
        &Call::FramebufferDepthStencil {
            context: 7, framebuffer: 0, rect: [0, 0, 2, 1], depth: None, stencil: Some(vec![0x5A, 0xFF]),
        },
    ]);
    // Neither binds a framebuffer: the record names its own.
    assert!(!exec.backend().calls.iter().any(|c| matches!(c, Call::BindFramebuffer { .. })));
    // Texels past `COPY_CHUNK_BYTES` reach the backend in runs of rows.
    let tall = FramebufferTexels { width: 4096, height: 33, buffer_offset: 0, ..depth };
    let wide = Command::SurfaceCreate { surface: 6, width: 4096, height: 33, depth_bits: 24, stencil_bits: 0, format: 0 };
    let mut exec = recording();
    create(&mut exec, 7);
    exec.backend_mut().guest.resize(0x3000 + 4096 * 33 * 2, 0);
    let s = encode(&[wide, Command::SurfaceBind { surface: 6 }, Command::FramebufferTexels(tall)]);
    let rows = [ext(0x3000, 4096 * 33 * 2)];
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &rows)]), completion(CompletionKind::Retired, 7, 1, 0));
    let runs: Vec<([i32; 4], usize)> = exec
        .backend()
        .calls
        .iter()
        .filter_map(|call| match call {
            Call::FramebufferDepthStencil { rect, depth: Some(depth), .. } => Some((*rect, depth.len())),
            _ => None,
        })
        .collect();
    assert_eq!(runs, [([0, 0, 4096, 32], 4096 * 32), ([0, 32, 4096, 1], 4096)]);

    // Each violation faults the context before anything runs: texels of
    // the surface with none bound, of an unknown framebuffer, of a pair
    // that the record does not take, of no size, and past their entry.
    let faults = |commands: &[Command], status| {
        let mut exec = recording();
        create(&mut exec, 7);
        let lost = completion(CompletionKind::ContextLost, 7, 1, status);
        assert_eq!(run_with(&mut exec, 1, &encode(commands), &[(KGPU_ACCESS_READ, &src)]), lost, "{commands:?}");
        assert_eq!(exec.backend().calls, [Call::CreateContext { context: 7 }, Call::DestroyContext { context: 7 }]);
    };
    let bound = |texels: FramebufferTexels| [surface, Command::SurfaceBind { surface: 5 }, Command::FramebufferTexels(texels)];
    faults(&[Command::FramebufferTexels(both)], EINVAL);
    faults(&[Command::FramebufferTexels(color)], ENOENT);
    faults(&bound(FramebufferTexels { format: tex::RGB, ..both }), EINVAL);
    faults(&bound(FramebufferTexels { width: 0, ..both }), EINVAL);
    faults(&bound(FramebufferTexels { buffer_offset: 8, ..both }), EINVAL);
    faults(&bound(FramebufferTexels { buffer: 1, ..both }), EINVAL);
}

#[test]
fn attach_unknown_object_faults() {
    use kgpu_stream::fb;
    let fb_create = Command::FramebufferCreate { framebuffer: 1 };
    // Attaching a renderbuffer or texture the context does not hold, or to
    // a framebuffer it does not hold, faults before anything runs.
    assert_faults_before_running(&encode(&[fb_create, attach(1, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, 2, fb::RENDERBUFFER)]), ENOENT);
    assert_faults_before_running(&encode(&[fb_create, attach(1, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 2, tex::TEXTURE_2D)]), ENOENT);
    assert_faults_before_running(&encode(&[rb_create(2), attach(1, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, 2, fb::RENDERBUFFER)]), ENOENT);
    assert_faults_before_running(&encode(&[Command::FramebufferBind { framebuffer: 1 }]), ENOENT);
    assert_faults_before_running(&encode(&[Command::FramebufferDestroy { framebuffer: 1 }]), ENOENT);
    assert_faults_before_running(&encode(&[Command::RenderbufferDestroy { renderbuffer: 1 }]), ENOENT);
    assert_faults_before_running(&encode(&[rb_storage(1, fb::RGBA4, 1, 1)]), ENOENT);
    // A destroyed object is unknown again.
    assert_faults_before_running(
        &encode(&[fb_create, rb_create(2), Command::RenderbufferDestroy { renderbuffer: 2 },
            attach(1, fb::DEPTH_ATTACHMENT, fb::RENDERBUFFER, 2, fb::RENDERBUFFER)]),
        ENOENT,
    );
    // Names, formats, sizes, attachment points, kinds, targets and levels
    // outside GLES 2.0's are EINVAL in a version 23 stream (OpenGL ES
    // 3.0's are version 24's, `es3_framebuffer_records`); duplicates
    // EEXIST.
    let v23 = |commands: &[Command]| {
        let mut s = encode(commands);
        s[4..6].copy_from_slice(&23u16.to_le_bytes());
        s
    };
    assert_faults_before_running(&encode(&[rb_create(0)]), EINVAL);
    assert_faults_before_running(&encode(&[rb_create(1), rb_create(1)]), EEXIST);
    assert_faults_before_running(&encode(&[Command::FramebufferCreate { framebuffer: 0 }]), EINVAL);
    assert_faults_before_running(&encode(&[fb_create, fb_create]), EEXIST);
    // DEPTH24_STENCIL8: a WebGL 2 format, but no GLES 2.0 one.
    assert_faults_before_running(&v23(&[rb_create(1), rb_storage(1, 0x88F0, 1, 1)]), EINVAL);
    assert_faults_before_running(&encode(&[rb_create(1), rb_storage(1, tex::RGB32F, 1, 1)]), EINVAL);
    // GL_OES_rgb8_rgba8's two formats are storage like Table 4.5's.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[rb_create(1), rb_storage(1, fb::RGB8, 2, 1), rb_storage(1, fb::RGBA8, 1, 2)]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(
        exec.backend().calls[1..],
        [
            Call::CreateRenderbuffer { context: 7, renderbuffer: 1 },
            Call::RenderbufferStorage { context: 7, renderbuffer: 1, internalformat: fb::RGB8, width: 2, height: 1 },
            Call::RenderbufferStorage { context: 7, renderbuffer: 1, internalformat: fb::RGBA8, width: 1, height: 2 },
        ]
    );
    let max = kgpu_stream::limits::MAX_RENDERBUFFER_SIZE;
    assert_faults_before_running(&encode(&[rb_create(1), rb_storage(1, fb::RGB565, max + 1, 1)]), EINVAL);
    assert_faults_before_running(&encode(&[rb_create(1), rb_storage(1, fb::RGB565, 1, -1)]), EINVAL);
    let with_rb = |a: Command| encode(&[fb_create, rb_create(2), a]);
    assert_faults_before_running(&v23(&[fb_create, rb_create(2), attach(1, 0x8CE1, fb::RENDERBUFFER, 2, fb::RENDERBUFFER)]), EINVAL);
    assert_faults_before_running(&with_rb(attach(1, 0x8CE4, fb::RENDERBUFFER, 2, fb::RENDERBUFFER)), EINVAL);
    assert_faults_before_running(&with_rb(attach(1, fb::COLOR_ATTACHMENT0, 0x1234, 2, fb::RENDERBUFFER)), EINVAL);
    assert_faults_before_running(&with_rb(attach(1, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, 2, tex::TEXTURE_2D)), EINVAL);
    assert_faults_before_running(&with_rb(attach(1, fb::COLOR_ATTACHMENT0, fb::NONE, 2, 0)), EINVAL);
    let with_tex = |a: Command| encode(&[fb_create, Command::TextureCreate { texture: 2, target: tex::TEXTURE_CUBE_MAP }, a]);
    assert_faults_before_running(&with_tex(attach(1, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 2, tex::TEXTURE_2D)), EINVAL);
    let level1 = Command::FramebufferAttach(kgpu_stream::FramebufferAttach {
        framebuffer: 1, attachment: fb::COLOR_ATTACHMENT0, kind: fb::TEXTURE, name: 2,
        target: tex::CUBE_MAP_POSITIVE_X, level: 1,
    });
    assert_faults_before_running(&v23(&[fb_create, Command::TextureCreate { texture: 2, target: tex::TEXTURE_CUBE_MAP }, level1]), EINVAL);
    let level99 = Command::FramebufferAttach(kgpu_stream::FramebufferAttach {
        framebuffer: 1, attachment: fb::COLOR_ATTACHMENT0, kind: fb::TEXTURE, name: 2,
        target: tex::CUBE_MAP_POSITIVE_X, level: 99,
    });
    assert_faults_before_running(&with_tex(level99), EINVAL);
    // A valid cube-face attachment and a detach run.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = with_tex(attach(1, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 2, tex::CUBE_MAP_NEGATIVE_Z));
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let s = encode(&[attach(1, fb::COLOR_ATTACHMENT0, fb::NONE, 0, 0)]);
    assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::Retired, 7, 2, 0));
}

#[test]
fn blit_invalidate_and_multisample_records() {
    use kgpu_stream::{BlitFramebuffer, InvalidateFramebuffer, RenderbufferStorageMultisample, fb};
    let surface = Command::SurfaceCreate { surface: 5, width: 8, height: 8, depth_bits: 24, stencil_bits: 8, format: 0 };
    let blit = BlitFramebuffer {
        read: 1, draw: 0, src: [0, 0, 4, 4], dst: [4, 8, 0, 4], mask: CLEAR_COLOR_BIT | CLEAR_DEPTH_BIT,
        filter: tex::NEAREST, resolve: Default::default(),
    };
    let invalidate = InvalidateFramebuffer { framebuffer: 0, attachments: 0b110, x: 1, y: 2, w: 3, h: 4 };
    let storage = RenderbufferStorageMultisample { renderbuffer: 3, samples: 4, internalformat: fb::RGBA8, width: 4, height: 4 };
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[
        surface,
        Command::SurfaceBind { surface: 5 },
        Command::FramebufferCreate { framebuffer: 1 },
        rb_create(3),
        Command::RenderbufferStorageMultisample(storage),
        attach(1, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, 3, fb::RENDERBUFFER),
        Command::BlitFramebuffer(blit),
        Command::InvalidateFramebuffer(invalidate),
        Command::InvalidateFramebuffer(InvalidateFramebuffer { framebuffer: 1, attachments: 0b100001, ..invalidate }),
    ]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let calls = &exec.backend().calls;
    let at = calls.iter().position(|c| matches!(c, Call::RenderbufferStorageMultisample { .. })).unwrap();
    assert_eq!(calls[at], Call::RenderbufferStorageMultisample { context: 7, storage });
    assert!(calls.contains(&Call::BlitFramebuffer { context: 7, blit }));
    assert!(calls.contains(&Call::InvalidateFramebuffer { context: 7, invalidate }));
    // Neither binds a framebuffer: the blit names both of its own.
    assert!(!calls.iter().any(|c| matches!(c, Call::BindFramebuffer { .. })));

    // Each violation faults before anything runs.
    let fbo = Command::FramebufferCreate { framebuffer: 1 };
    let with_surface = |c: Command| encode(&[surface, Command::SurfaceBind { surface: 5 }, fbo, c]);
    // A blit of the surface with none bound, of an unknown framebuffer,
    // with a mask or filter ES 3.0 refuses.
    assert_faults_before_running(&encode(&[fbo, Command::BlitFramebuffer(blit)]), EINVAL);
    assert_faults_before_running(&with_surface(Command::BlitFramebuffer(BlitFramebuffer { read: 2, ..blit })), ENOENT);
    assert_faults_before_running(&with_surface(Command::BlitFramebuffer(BlitFramebuffer { mask: 0, ..blit })), EINVAL);
    assert_faults_before_running(
        &with_surface(Command::BlitFramebuffer(BlitFramebuffer { filter: tex::LINEAR, ..blit })),
        EINVAL,
    );
    // A resolve reaches the backend whole; one that names no depth format
    // for a mask with depth faults.
    let resolve =
        kgpu_stream::BlitResolve { width: 4, height: 4, color: fb::RGBA8, depth: tex::DEPTH24_STENCIL8, stencil: 0 };
    let resolved = BlitFramebuffer { resolve, ..blit };
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[surface, Command::SurfaceBind { surface: 5 }, fbo, Command::BlitFramebuffer(resolved)]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    assert!(exec.backend().calls.contains(&Call::BlitFramebuffer { context: 7, blit: resolved }));
    let no_depth = kgpu_stream::BlitResolve { depth: 0, ..resolve };
    assert_faults_before_running(
        &with_surface(Command::BlitFramebuffer(BlitFramebuffer { resolve: no_depth, ..blit })),
        EINVAL,
    );
    // An invalidation of the surface's fourth point, of a negative size,
    // of the surface with none bound, of an unknown framebuffer.
    let inv = |i: InvalidateFramebuffer| Command::InvalidateFramebuffer(i);
    assert_faults_before_running(&with_surface(inv(InvalidateFramebuffer { attachments: 0b1000, ..invalidate })), EINVAL);
    assert_faults_before_running(&with_surface(inv(InvalidateFramebuffer { w: -1, ..invalidate })), EINVAL);
    assert_faults_before_running(&encode(&[inv(invalidate)]), EINVAL);
    assert_faults_before_running(&encode(&[inv(InvalidateFramebuffer { framebuffer: 4, ..invalidate })]), ENOENT);
    // Multisampled storage of an integer format, of more samples than
    // MAX_SAMPLES, of none, past the size limit, of an unknown renderbuffer.
    let ms = |r: RenderbufferStorageMultisample| encode(&[rb_create(3), Command::RenderbufferStorageMultisample(r)]);
    assert_faults_before_running(&ms(RenderbufferStorageMultisample { internalformat: tex::RGBA8UI, ..storage }), EINVAL);
    assert_faults_before_running(&ms(RenderbufferStorageMultisample { samples: 5, ..storage }), EINVAL);
    assert_faults_before_running(&ms(RenderbufferStorageMultisample { samples: 0, ..storage }), EINVAL);
    let max = kgpu_stream::limits::MAX_RENDERBUFFER_SIZE;
    assert_faults_before_running(&ms(RenderbufferStorageMultisample { width: max + 1, ..storage }), EINVAL);
    assert_faults_before_running(&encode(&[Command::RenderbufferStorageMultisample(storage)]), ENOENT);
    // A version 23 stream has none of them.
    let mut s = encode(&[rb_create(3), Command::RenderbufferStorageMultisample(storage)]);
    s[4..6].copy_from_slice(&23u16.to_le_bytes());
    assert_faults_before_running(&s, EPROTO);
}

#[test]
fn es3_framebuffer_records() {
    use kgpu_stream::{ClearBuffer, FramebufferAttachLayer, fb};
    let fb_create = Command::FramebufferCreate { framebuffer: 1 };
    let array = Command::TextureCreate { texture: 2, target: tex::TEXTURE_2D_ARRAY };
    let layer = |attachment, texture, level, layer| {
        Command::FramebufferAttachLayer(FramebufferAttachLayer { framebuffer: 1, attachment, texture, level, layer })
    };
    let buffers = |draw, read| Command::FramebufferBuffers { framebuffer: 1, draw, read };
    let color = ClearBuffer { buffer: fb::CLEAR_COLOR, drawbuffer: 2, kind: fb::CLEAR_UINT, value: [1, 2, 3, 4], depth: 0.0, stencil: 0 };
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[
        fb_create,
        array,
        rb_create(3),
        rb_storage(3, tex::RGBA32UI, 4, 4),
        layer(fb::COLOR_ATTACHMENT2, 2, 1, 5),
        attach(1, fb::COLOR_ATTACHMENT3, fb::RENDERBUFFER, 3, fb::RENDERBUFFER),
        buffers(0b1101, fb::COLOR_ATTACHMENT3),
        Command::FramebufferBind { framebuffer: 1 },
        Command::ClearBuffer(color),
        layer(fb::COLOR_ATTACHMENT2, 0, 0, 0),
    ]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(
        exec.backend().calls[5..],
        [
            Call::FramebufferAttachLayer {
                context: 7,
                attach: FramebufferAttachLayer { framebuffer: 1, attachment: fb::COLOR_ATTACHMENT2, texture: 2, level: 1, layer: 5 },
            },
            Call::FramebufferAttach {
                context: 7,
                attach: kgpu_stream::FramebufferAttach {
                    framebuffer: 1, attachment: fb::COLOR_ATTACHMENT3, kind: fb::RENDERBUFFER, name: 3,
                    target: fb::RENDERBUFFER, level: 0,
                },
            },
            Call::FramebufferBuffers { context: 7, framebuffer: 1, draw: 0b1101, read: fb::COLOR_ATTACHMENT3 },
            Call::BindFramebuffer { context: 7, framebuffer: 1 },
            Call::ClearBuffer { context: 7, clear: color },
            Call::FramebufferAttachLayer {
                context: 7,
                attach: FramebufferAttachLayer { framebuffer: 1, attachment: fb::COLOR_ATTACHMENT2, texture: 0, level: 0, layer: 0 },
            },
        ]
    );
    // Destroying a texture attached by layer detaches it first.
    let s = encode(&[layer(fb::COLOR_ATTACHMENT1, 2, 0, 0), Command::TextureDestroy { texture: 2 }]);
    assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::Retired, 7, 2, 0));
    let calls = &exec.backend().calls;
    assert!(calls.iter().any(|c| *c == Call::FramebufferAttach {
        context: 7,
        attach: kgpu_stream::FramebufferAttach {
            framebuffer: 1, attachment: fb::COLOR_ATTACHMENT1, kind: fb::NONE, name: 0, target: 0, level: 0,
        },
    }));

    // Each violation faults before anything runs.
    let with = |c: Command| encode(&[fb_create, array, c]);
    // A layer past the level's depth, a level past the target's, a 2D
    // texture, an unknown texture, a detach with a level.
    let max_depth = tex::max_depth(tex::TEXTURE_2D_ARRAY, 0).unwrap();
    assert_faults_before_running(&with(layer(fb::COLOR_ATTACHMENT0, 2, 0, max_depth)), EINVAL);
    assert_faults_before_running(&with(layer(fb::COLOR_ATTACHMENT0, 2, 0, -1)), EINVAL);
    assert_faults_before_running(&with(layer(fb::COLOR_ATTACHMENT0, 2, 99, 0)), EINVAL);
    assert_faults_before_running(&with(layer(fb::COLOR_ATTACHMENT0, 9, 0, 0)), ENOENT);
    assert_faults_before_running(&with(layer(fb::COLOR_ATTACHMENT0, 0, 1, 0)), EINVAL);
    assert_faults_before_running(&with(layer(0x8CE4, 2, 0, 0)), EINVAL);
    assert_faults_before_running(
        &encode(&[fb_create, Command::TextureCreate { texture: 2, target: tex::TEXTURE_2D }, layer(fb::COLOR_ATTACHMENT0, 2, 0, 0)]),
        EINVAL,
    );
    // Draw buffers past the four color attachments, a read buffer that is
    // no color attachment, an unknown framebuffer.
    assert_faults_before_running(&with(buffers(0b10000, fb::READ_NONE)), EINVAL);
    assert_faults_before_running(&with(buffers(1, fb::COLOR_ATTACHMENT0 + 4)), EINVAL);
    assert_faults_before_running(&with(buffers(1, fb::DEPTH_ATTACHMENT)), EINVAL);
    assert_faults_before_running(&encode(&[buffers(1, fb::READ_NONE)]), ENOENT);
    // A clear record outside its rules, or with no target bound.
    let clear = |c: ClearBuffer| encode(&[fb_create, Command::FramebufferBind { framebuffer: 1 }, Command::ClearBuffer(c)]);
    assert_faults_before_running(&clear(ClearBuffer { drawbuffer: 4, ..color }), EINVAL);
    assert_faults_before_running(&clear(ClearBuffer { buffer: fb::CLEAR_DEPTH, ..color }), EINVAL);
    assert_faults_before_running(&encode(&[Command::ClearBuffer(color)]), EINVAL);
    // A version 23 stream has none of them, nor OpenGL ES 3.0's read types.
    let mut s = encode(&[fb_create, buffers(1, fb::READ_NONE)]);
    s[4..6].copy_from_slice(&23u16.to_le_bytes());
    assert_faults_before_running(&s, EPROTO);
}

#[test]
fn es3_read_types_size_their_reads() {
    use kgpu_stream::fb;
    // An unsigned integer read writes 16 bytes a pixel, a packed one 4.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[
        Command::FramebufferCreate { framebuffer: 1 },
        Command::FramebufferBind { framebuffer: 1 },
        Command::ReadPixels { x: 0, y: 0, w: 2, h: 2, type_: tex::UNSIGNED_INT, buffer: 0 },
    ]);
    let small = [ext(0x2000, 63)];
    let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &small)]);
    assert_eq!(exec.answer(&r, &s).kind, CompletionKind::ContextLost);
    let mut exec = recording();
    create(&mut exec, 7);
    let dst = [ext(0x2000, 64)];
    let r = submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(exec.answer(&r, &s), completion(CompletionKind::Retired, 7, 1, 0));
    assert!(exec.backend().calls.iter().any(|c| matches!(c, Call::ReadPixels { type_: tex::UNSIGNED_INT, .. })));
    // A packed read fits w*h*4.
    let s = encode(&[Command::ReadPixels { x: 0, y: 0, w: 2, h: 2, type_: tex::UNSIGNED_INT_2_10_10_10_REV, buffer: 0 }]);
    let exact = [ext(0x2000, 16)];
    let r = submit(7, 2, s.len(), &[(KGPU_ACCESS_WRITE, &exact)]);
    assert_eq!(exec.answer(&r, &s), completion(CompletionKind::Retired, 7, 2, 0));
    // Into a pack buffer, an integer read's offset is a multiple of 4.
    let pack = |offset| Command::ReadPixelsToBuffer(kgpu_stream::ReadPixelsToBuffer {
        x: 0, y: 0, w: 1, h: 1, type_: tex::INT, buffer: 4, offset, stride: 16, flip: false,
    });
    let with_buffer = |c| encode(&[
        Command::FramebufferCreate { framebuffer: 1 }, Command::FramebufferBind { framebuffer: 1 },
        Command::BufferCreate { buffer: 4 },
        Command::BufferData { buffer: 4, size: 64, usage: buf::STATIC_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 },
        c,
    ]);
    assert_faults_before_running(&with_buffer(pack(2)), EINVAL);
    let _ = fb::read_unit(tex::INT);
}

#[test]
fn read_from_fbo() {
    use kgpu_stream::fb;
    // A framebuffer object is a target of clears, reads and copies with no
    // surface bound at all; FramebufferBind 0 returns to the surface,
    // which then must exist.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[
        Command::TextureCreate { texture: 3, target: tex::TEXTURE_2D },
        Command::TextureImage(TextureImage {
            texture: 3, face: tex::TEXTURE_2D, level: 0, internalformat: tex::RGBA, width: 4, height: 4,
            format: tex::RGBA, type_: tex::UNSIGNED_SHORT_4_4_4_4, buffer: tex::NO_BUFFER,
            buffer_offset: 0,
        }),
        rb_create(4),
        rb_storage(4, fb::DEPTH_COMPONENT16, 4, 4),
        Command::FramebufferCreate { framebuffer: 1 },
        attach(1, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 3, tex::TEXTURE_2D),
        attach(1, fb::DEPTH_ATTACHMENT, fb::RENDERBUFFER, 4, fb::RENDERBUFFER),
        Command::FramebufferBind { framebuffer: 1 },
        Command::Clear { mask: CLEAR_COLOR_BIT | CLEAR_DEPTH_BIT },
        Command::ReadPixels { type_: tex::UNSIGNED_BYTE, x: 0, y: 0, w: 4, h: 4, buffer: 0 },
    ]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let calls = &exec.backend().calls[1..];
    assert_eq!(
        calls[2..],
        [
            Call::CreateRenderbuffer { context: 7, renderbuffer: 4 },
            Call::RenderbufferStorage { context: 7, renderbuffer: 4, internalformat: fb::DEPTH_COMPONENT16, width: 4, height: 4 },
            Call::CreateFramebuffer { context: 7, framebuffer: 1 },
            Call::FramebufferAttach { context: 7, attach: kgpu_stream::FramebufferAttach {
                framebuffer: 1, attachment: fb::COLOR_ATTACHMENT0, kind: fb::TEXTURE, name: 3, target: tex::TEXTURE_2D, level: 0 } },
            Call::FramebufferAttach { context: 7, attach: kgpu_stream::FramebufferAttach {
                framebuffer: 1, attachment: fb::DEPTH_ATTACHMENT, kind: fb::RENDERBUFFER, name: 4, target: fb::RENDERBUFFER, level: 0 } },
            Call::BindFramebuffer { context: 7, framebuffer: 1 },
            Call::Clear { context: 7, mask: CLEAR_COLOR_BIT | CLEAR_DEPTH_BIT },
            Call::ReadPixels { type_: tex::UNSIGNED_BYTE, context: 7, x: 0, y: 0, w: 4, h: 4, dst: target(1, 0, 64) },
        ]
    );
    // The binding persists across streams; back on 0, with no surface, a
    // clear has no target.
    let s = encode(&[Command::Clear { mask: CLEAR_COLOR_BIT }]);
    assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::Retired, 7, 2, 0));
    let s = encode(&[Command::FramebufferBind { framebuffer: 0 }, Command::Clear { mask: CLEAR_COLOR_BIT }]);
    assert_eq!(run(&mut exec, 7, 3, &s), completion(CompletionKind::ContextLost, 7, 3, EINVAL));
}

#[test]
fn destroying_an_attached_object_detaches_it_from_every_framebuffer() {
    use kgpu_stream::fb;
    // GLES 2.0 detaches a deleted object from the bound framebuffer only,
    // and the guest driver models that; the executor's objects die at
    // once, so it detaches them from every framebuffer that holds them,
    // and a destroyed framebuffer that was bound leaves the surface bound.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[
        rb_create(4),
        Command::FramebufferCreate { framebuffer: 1 },
        Command::FramebufferCreate { framebuffer: 2 },
        attach(1, fb::STENCIL_ATTACHMENT, fb::RENDERBUFFER, 4, fb::RENDERBUFFER),
        attach(2, fb::STENCIL_ATTACHMENT, fb::RENDERBUFFER, 4, fb::RENDERBUFFER),
        Command::FramebufferBind { framebuffer: 2 },
    ]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let from = exec.backend().calls.len();
    let s = encode(&[Command::RenderbufferDestroy { renderbuffer: 4 }, Command::FramebufferDestroy { framebuffer: 2 }]);
    assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::Retired, 7, 2, 0));
    let none = |framebuffer| Call::FramebufferAttach { context: 7, attach: kgpu_stream::FramebufferAttach {
        framebuffer, attachment: fb::STENCIL_ATTACHMENT, kind: fb::NONE, name: 0, target: 0, level: 0 } };
    assert_eq!(
        exec.backend().calls[from..],
        [none(1), none(2), Call::DestroyRenderbuffer { context: 7, renderbuffer: 4 }, Call::DestroyFramebuffer { context: 7, framebuffer: 2 }]
    );
    // Framebuffer 2 was bound: now the surface is the target, and there is
    // none.
    let s = encode(&[Command::Clear { mask: CLEAR_COLOR_BIT }]);
    assert_eq!(run(&mut exec, 7, 3, &s), completion(CompletionKind::ContextLost, 7, 3, EINVAL));
}

#[test]
fn a_refused_framebuffer_clear_faults_its_stream() {
    // The driver clears only framebuffers it models as complete, so a
    // renderer that refuses the clear (incomplete for WebGL 2) is a driver
    // defect the context faults for.
    let mut exec = recording();
    create(&mut exec, 7);
    exec.backend_mut().clear_result = Err(EIO);
    let s = encode(&[Command::FramebufferCreate { framebuffer: 1 }, Command::FramebufferBind { framebuffer: 1 },
        Command::Clear { mask: CLEAR_COLOR_BIT }]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::ContextLost, 7, 1, EIO));
}

/// A stream that makes 2D texture 1 with a `w`x`h` image of `format` /
/// `type_` on a 64x64 surface, then sub-copies `copy` into it.
fn copy_sub_stream(format: u32, type_: u32, w: i32, h: i32, copy: TextureCopySub) -> Vec<u8> {
    stream(7, |e| {
        e.surface_create(SURFACE, 64, 64, 0, 0, 0).unwrap();
        e.surface_bind(SURFACE).unwrap();
        e.texture_create(1, tex::TEXTURE_2D).unwrap();
        e.texture_image(&image_of(1, format, type_, w, h)).unwrap();
        e.texture_copy_sub(&copy).unwrap();
    })
}

fn image_of(texture: u32, format: u32, type_: u32, width: i32, height: i32) -> TextureImage {
    TextureImage {
        texture, face: tex::TEXTURE_2D, level: 0, internalformat: format, width, height, format, type_,
        buffer: tex::NO_BUFFER,
        buffer_offset: 0,
    }
}

fn sub_copy(format: u32, type_: u32, source: (u32, u32), width: i32, height: i32) -> TextureCopySub {
    TextureCopySub {
        texture: 1, face: tex::TEXTURE_2D, level: 0, xoffset: 1, yoffset: 2, x: 3, y: 4, width, height, format, type_,
        source_format: source.0, source_type: source.1, flip_y: false,
    }
}

/// The backend calls after the stream's setup (context, surface, texture).
fn copy_calls(exec: &Executor<RecordingBackend>) -> &[Call] {
    &exec.backend().calls[5..]
}

#[test]
fn equal_component_sizes_copy_in_one_platform_call() {
    let surface = (tex::RGBA, tex::UNSIGNED_BYTE);
    for (format, type_) in [(tex::RGBA, tex::UNSIGNED_BYTE), (tex::RGB, tex::UNSIGNED_BYTE), (tex::LUMINANCE, tex::UNSIGNED_BYTE)] {
        let copy = sub_copy(format, type_, surface, 2, 2);
        let mut exec = recording();
        create(&mut exec, 7);
        let s = copy_sub_stream(format, type_, 8, 8, copy);
        assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
        assert_eq!(copy_calls(&exec), [Call::TextureCopySub { context: 7, copy }], "{format:#x}");
    }
}

#[test]
fn a_color_copy_between_component_sizes_blits() {
    // Task 6 review: the RGBA8 surface into 4444 and 565 images, and a 4444
    // buffer into an RGBA8 one; WebGL 2 refuses each as one copy.
    let cases = [
        ((tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4), (tex::RGBA, tex::UNSIGNED_BYTE)),
        ((tex::RGB, tex::UNSIGNED_SHORT_5_6_5), (tex::RGBA, tex::UNSIGNED_BYTE)),
        ((tex::RGBA, tex::UNSIGNED_BYTE), (tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4)),
        ((tex::RGB, tex::UNSIGNED_SHORT_5_6_5), (tex::RGBA, tex::UNSIGNED_SHORT_5_5_5_1)),
    ];
    for ((format, type_), source) in cases {
        let copy = sub_copy(format, type_, source, 2, 2);
        let mut exec = recording();
        create(&mut exec, 7);
        let s = copy_sub_stream(format, type_, 8, 8, copy);
        assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
        assert_eq!(copy_calls(&exec), [Call::TextureBlitSub { context: 7, copy }], "{format:#x}/{type_:#x}");
    }
    // A blit the platform refuses for another reason faults the context.
    let copy = sub_copy(tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4, (tex::RGBA, tex::UNSIGNED_BYTE), 2, 2);
    let mut exec = recording();
    exec.backend_mut().blit_result = Err(EIO);
    create(&mut exec, 7);
    let s = copy_sub_stream(tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4, 8, 8, copy);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::ContextLost, 7, 1, EIO));
}

#[test]
fn an_image_that_cannot_take_a_blit_is_copied_through_memory() {
    let copy = sub_copy(tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4, (tex::RGBA, tex::UNSIGNED_BYTE), 2, 1);
    let mut exec = recording();
    exec.backend_mut().blit_result = Err(ENOTSUP);
    exec.backend_mut().read_pixel = |x, _| if x == 3 { [255, 0, 0, 255] } else { [51, 102, 153, 255] };
    create(&mut exec, 7);
    let s = copy_sub_stream(tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4, 8, 8, copy);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let sub = TextureSubImage {
        texture: 1, face: tex::TEXTURE_2D, level: 0, x: 1, y: 2, width: 2, height: 1, format: tex::RGBA,
        type_: tex::UNSIGNED_SHORT_4_4_4_4, buffer: 0,
        buffer_offset: 0,
    };
    assert_eq!(
        copy_calls(&exec),
        [
            Call::TextureBlitSub { context: 7, copy },
            Call::ReadRgba8 { context: 7, x: 3, y: 4, w: 2, h: 1 },
            // Red, then (3, 6, 9, 15) of 15, as little-endian 4444.
            Call::TextureSubImageBytes { context: 7, image: sub, src: vec![0x0f, 0xf0, 0x9f, 0x36] },
        ]
    );
}

#[test]
fn alpha_and_luminance_copies_convert_in_row_chunks() {
    // ALPHA, LUMINANCE and LUMINANCE_ALPHA images cannot be blit targets
    // in WebGL 2: read as RGBA8, converted per Table 3.9, uploaded.
    let source = (tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4);
    for (format, want) in [
        (tex::LUMINANCE_ALPHA, vec![3u8, 0xff]),
        (tex::LUMINANCE, vec![3]),
        (tex::ALPHA, vec![0xff]),
    ] {
        let copy = sub_copy(format, tex::UNSIGNED_BYTE, source, 2, 2);
        let mut exec = recording();
        create(&mut exec, 7);
        let s = copy_sub_stream(format, tex::UNSIGNED_BYTE, 8, 8, copy);
        assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
        // The default pixel at (x, y) is (x, y, 0x40, 0xff): luminance
        // takes red.
        let px = |x: u8| -> Vec<u8> {
            match format {
                tex::LUMINANCE_ALPHA => vec![x, 0xff],
                tex::LUMINANCE => vec![x],
                _ => vec![0xff],
            }
        };
        let src: Vec<u8> = [px(3), px(4), px(3), px(4)].concat();
        assert_eq!(&src[..want.len()], &want[..], "{format:#x}");
        let sub = TextureSubImage {
            texture: 1, face: tex::TEXTURE_2D, level: 0, x: 1, y: 2, width: 2, height: 2, format,
            type_: tex::UNSIGNED_BYTE, buffer: 0,
            buffer_offset: 0,
        };
        assert_eq!(
            copy_calls(&exec),
            [
                Call::ReadRgba8 { context: 7, x: 3, y: 4, w: 2, h: 2 },
                Call::TextureSubImageBytes { context: 7, image: sub, src },
            ],
            "{format:#x}"
        );
    }
    // The widest copy reads 16 rows at a time: COPY_CHUNK_BYTES of RGBA8.
    let max = kgpu_stream::limits::MAX_TEXTURE_SIZE;
    let copy = TextureCopySub { xoffset: 0, yoffset: 0, x: 0, y: 0, ..sub_copy(tex::LUMINANCE_ALPHA, tex::UNSIGNED_BYTE, source, max, 40) };
    let mut exec = recording();
    create(&mut exec, 7);
    let s = copy_sub_stream(tex::LUMINANCE_ALPHA, tex::UNSIGNED_BYTE, max, 40, copy);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let reads: Vec<(i32, i32)> = copy_calls(&exec)
        .iter()
        .filter_map(|c| match *c { Call::ReadRgba8 { y, h, w, .. } => { assert_eq!(w, max); Some((y, h)) } _ => None })
        .collect();
    assert_eq!(reads, [(0, 16), (16, 16), (32, 8)]);
    assert_eq!(COPY_CHUNK_BYTES, 16 * max as usize * 4);
    let uploads: Vec<(i32, i32, usize)> = copy_calls(&exec)
        .iter()
        .filter_map(|c| match c { Call::TextureSubImageBytes { image, src, .. } => Some((image.y, image.height, src.len())), _ => None })
        .collect();
    assert_eq!(uploads, [(0, 16, 16 * max as usize * 2), (16, 16, 16 * max as usize * 2), (32, 8, 8 * max as usize * 2)]);
}

#[test]
fn destroying_an_attached_texture_detaches_it_from_every_framebuffer() {
    use kgpu_stream::fb;
    // As for renderbuffers: the 2D texture at color of two framebuffers,
    // and a cube face at a third, all lose it before the texture dies.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[
        Command::TextureCreate { texture: 3, target: tex::TEXTURE_2D },
        Command::TextureCreate { texture: 5, target: tex::TEXTURE_CUBE_MAP },
        Command::FramebufferCreate { framebuffer: 1 },
        Command::FramebufferCreate { framebuffer: 2 },
        Command::FramebufferCreate { framebuffer: 3 },
        attach(1, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 3, tex::TEXTURE_2D),
        attach(2, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 3, tex::TEXTURE_2D),
        attach(3, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 5, tex::CUBE_MAP_POSITIVE_X),
        Command::FramebufferBind { framebuffer: 1 },
    ]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let from = exec.backend().calls.len();
    let s = encode(&[Command::TextureDestroy { texture: 3 }]);
    assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::Retired, 7, 2, 0));
    let none = |framebuffer| Call::FramebufferAttach { context: 7, attach: kgpu_stream::FramebufferAttach {
        framebuffer, attachment: fb::COLOR_ATTACHMENT0, kind: fb::NONE, name: 0, target: 0, level: 0 } };
    assert_eq!(exec.backend().calls[from..], [none(1), none(2), Call::DestroyTexture { context: 7, texture: 3 }]);
    // Framebuffer 3 still holds the cube face; attaching the dead texture
    // anywhere is now unknown.
    let s = encode(&[attach(2, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 3, tex::TEXTURE_2D)]);
    assert_eq!(run(&mut exec, 7, 3, &s), completion(CompletionKind::ContextLost, 7, 3, ENOENT));
}

/// A stream of `n` creates of one kind, in a buffer big enough for them.
fn many_creates(n: u32, create: fn(u32) -> Command) -> Vec<u8> {
    let mut out = vec![0u8; STREAM_HEADER_SIZE + n as usize * (RECORD_HEADER_SIZE + 4)];
    let mut e = Encoder::new(&mut out, 7);
    for name in 1..=n {
        e.command(&create(name)).unwrap();
    }
    let len = e.finish().unwrap();
    out.truncate(len);
    out
}

#[test]
fn renderbuffer_and_framebuffer_tables_are_bounded() {
    // MAX_RENDERBUFFERS_PER_CONTEXT and MAX_FRAMEBUFFERS_PER_CONTEXT
    // (16,384 each): the guest driver mirrors both and answers
    // GL_OUT_OF_MEMORY first, so one more is a defect that faults.
    let kinds: [(usize, fn(u32) -> Command); 2] = [
        (MAX_RENDERBUFFERS_PER_CONTEXT, |renderbuffer| Command::RenderbufferCreate { renderbuffer }),
        (MAX_FRAMEBUFFERS_PER_CONTEXT, |framebuffer| Command::FramebufferCreate { framebuffer }),
    ];
    for (max, make) in kinds {
        let mut exec = recording();
        create(&mut exec, 7);
        let full = many_creates(max as u32, make);
        assert_eq!(run(&mut exec, 7, 1, &full), completion(CompletionKind::Retired, 7, 1, 0));
        let calls = exec.backend().calls.len();
        let one_more = encode(&[make(max as u32 + 1)]);
        assert_eq!(run(&mut exec, 7, 2, &one_more), completion(CompletionKind::ContextLost, 7, 2, ENOSPC));
        // The refused create never reached the backend; the fault destroyed
        // the context.
        assert_eq!(exec.backend().calls[calls..], [Call::DestroyContext { context: 7 }]);
    }
    // In one stream too, before any of it runs. A stream holds at most
    // MAX_RECORDS (16,384) records (stream version 20), so the table is
    // filled but one first, then one stream makes two.
    let mut exec = recording();
    create(&mut exec, 7);
    let first = many_creates(MAX_RENDERBUFFERS_PER_CONTEXT as u32 - 1, |renderbuffer| Command::RenderbufferCreate { renderbuffer });
    assert_eq!(run(&mut exec, 7, 1, &first), completion(CompletionKind::Retired, 7, 1, 0));
    let calls = exec.backend().calls.len();
    let last = MAX_RENDERBUFFERS_PER_CONTEXT as u32;
    let two = encode(&[Command::RenderbufferCreate { renderbuffer: last }, Command::RenderbufferCreate { renderbuffer: last + 1 }]);
    assert_eq!(run(&mut exec, 7, 2, &two), completion(CompletionKind::ContextLost, 7, 2, ENOSPC));
    assert_eq!(exec.backend().calls[calls..], [Call::DestroyContext { context: 7 }]);
}

// ---------------------------------------------------------------------
// Buffer twins (Ruling S15) and vertex arrays (stream version 9).

use kgpu_stream::{AttribPointer, vtx};

fn data(buffer: u32, size: u32, usage: u32, src: u32) -> Command {
    Command::BufferData { buffer, size, usage, src, target: buf::ARRAY_BUFFER, src_offset: 0 }
}

fn pointer(index: u32, buffer: u32) -> AttribPointer {
    AttribPointer { index, buffer, size: 3, type_: vtx::FLOAT, normalized: false, stride: 12, offset: 0 }
}

/// The backend calls after the first `skip`.
fn calls_after(exec: &Executor<RecordingBackend>, skip: usize) -> &[Call] {
    &exec.backend().calls[skip..]
}

#[test]
fn twins_created_lazily_and_seeded() {
    let (other, element) = (Twin::Other, Twin::Element);
    let src = [ext(0x3000, 64)];
    let mut exec = recording();
    create(&mut exec, 7);
    // A buffer with no store holds no WebGL buffer; a store's first data
    // makes the other-data twin, through which slice 3 filled every store.
    let s = encode(&[Command::BufferCreate { buffer: 4 }, Command::BufferCreate { buffer: 5 }, Command::BufferDestroy { buffer: 5 }]);
    assert_eq!(run_with(&mut exec, 1, &s, &[]), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(calls_after(&exec, 1), []);
    let s = encode(&[data(4, 8, buf::STATIC_DRAW, 0), data(4, 3, buf::DYNAMIC_DRAW, buf::NO_SOURCE)]);
    assert_eq!(run_with(&mut exec, 2, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 2, 0));
    assert_eq!(
        calls_after(&exec, 1),
        [
            Call::CreateBuffer { context: 7, buffer: 4, twin: other },
            Call::BufferData { context: 7, buffer: 4, twin: other, size: 8, usage: buf::STATIC_DRAW, src: Some(vec![ext(0x3000, 8)]) },
            Call::BufferData { context: 7, buffer: 4, twin: other, size: 3, usage: buf::DYNAMIC_DRAW, src: None },
        ]
    );
    // The first element use makes the element twin and seeds it from the
    // other one with the store as it is now, in the GPU worker; a second
    // use makes nothing.
    let before = exec.backend().calls.len();
    assert_eq!(exec.ensure_twin(7, 4, element), Ok(()));
    assert_eq!(exec.ensure_twin(7, 4, element), Ok(()));
    assert_eq!(exec.ensure_twin(7, 4, other), Ok(()));
    assert_eq!(
        calls_after(&exec, before),
        [
            Call::CreateBuffer { context: 7, buffer: 4, twin: element },
            Call::SeedBuffer { context: 7, buffer: 4, from: other, size: 3, usage: buf::DYNAMIC_DRAW },
        ]
    );
    // Data ops update every twin; a destroy releases both.
    let before = exec.backend().calls.len();
    let s = encode(&[
        Command::BufferSubData { buffer: 4, offset: 1, size: 2, src: 0, src_offset: 0 },
        data(4, 6, buf::STREAM_DRAW, buf::NO_SOURCE),
        Command::BufferDestroy { buffer: 4 },
    ]);
    assert_eq!(run_with(&mut exec, 3, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 3, 0));
    let sub = |twin| Call::BufferSubData { context: 7, buffer: 4, twin, offset: 1, src: vec![ext(0x3000, 2)] };
    let store = |twin| Call::BufferData { context: 7, buffer: 4, twin, size: 6, usage: buf::STREAM_DRAW, src: None };
    let destroy = |twin| Call::DestroyBuffer { context: 7, buffer: 4, twin };
    assert_eq!(
        calls_after(&exec, before),
        [sub(other), sub(element), store(other), store(element), destroy(other), destroy(element)]
    );
    // An unknown buffer, or a context that is not live, has no twins to
    // make.
    assert_eq!(exec.ensure_twin(7, 4, element), Err(ENOENT));
    assert_eq!(exec.ensure_twin(8, 1, element), Err(ENOENT));
}

#[test]
fn element_hinted_store_makes_the_element_twin_first() {
    // Ruling F8b: a store specified while bound as indices makes the
    // element twin first, so the common index buffer needs no seed and no
    // second upload; a later array use seeds the other twin from it.
    let (other, element) = (Twin::Other, Twin::Element);
    let src = [ext(0x3000, 64)];
    let mut exec = recording();
    create(&mut exec, 7);
    let indices = Command::BufferData { buffer: 4, size: 8, usage: buf::STATIC_DRAW, src: 0, target: buf::ELEMENT_ARRAY_BUFFER, src_offset: 0 };
    let s = encode(&[Command::BufferCreate { buffer: 4 }, indices, data(4, 6, buf::DYNAMIC_DRAW, buf::NO_SOURCE)]);
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(
        calls_after(&exec, 1),
        [
            Call::CreateBuffer { context: 7, buffer: 4, twin: element },
            Call::BufferData { context: 7, buffer: 4, twin: element, size: 8, usage: buf::STATIC_DRAW, src: Some(vec![ext(0x3000, 8)]) },
            // A hint names the first twin only: the store goes to the twin
            // the buffer has.
            Call::BufferData { context: 7, buffer: 4, twin: element, size: 6, usage: buf::DYNAMIC_DRAW, src: None },
        ]
    );
    let before = exec.backend().calls.len();
    let s = encode(&[Command::AttribPointer(pointer(0, 4))]);
    assert_eq!(run_with(&mut exec, 2, &s, &[]), completion(CompletionKind::Retired, 7, 2, 0));
    assert_eq!(
        calls_after(&exec, before),
        [
            Call::CreateBuffer { context: 7, buffer: 4, twin: other },
            Call::SeedBuffer { context: 7, buffer: 4, from: element, size: 6, usage: buf::DYNAMIC_DRAW },
            Call::AttribPointer { context: 7, pointer: pointer(0, 4) },
        ]
    );
    // Any other hint faults the stream before it runs.
    let bad = Command::BufferData { buffer: 1, size: 1, usage: buf::STATIC_DRAW, src: buf::NO_SOURCE, target: 0x8F36, src_offset: 0 };
    assert_faults_before_running(&encode(&[Command::BufferCreate { buffer: 1 }, bad]), EINVAL);
}

#[test]
fn buffer_read_copies_a_store_region() {
    // Ruling F8b: the guest driver reads a store back into a WRITE entry
    // when it needs the data on the CPU and holds no copy.
    let src = [ext(0x3000, 64)];
    let dst = [ext(0x8000, 2), ext(0x9000, 16)];
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[
        Command::BufferCreate { buffer: 4 },
        data(4, 12, buf::STATIC_DRAW, 0),
        Command::BufferRead { buffer: 4, offset: 4, size: 6, dst: 1 },
        // A buffer with no store reads nothing.
        Command::BufferCreate { buffer: 5 },
        Command::BufferRead { buffer: 5, offset: 0, size: 0, dst: 1 },
    ]);
    let tables: &[(u32, &[Extent])] = &[(KGPU_ACCESS_READ, &src), (KGPU_ACCESS_WRITE, &dst)];
    assert_eq!(run_with(&mut exec, 1, &s, tables), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(
        calls_after(&exec, 3),
        [Call::ReadBuffer { context: 7, buffer: 4, twin: Twin::Other, offset: 4, dst: target(1, 1, 6) }]
    );
    // A region past the store, an unknown buffer, a read-only or short
    // destination, and a missing entry fault before anything runs.
    let read = |buffer, offset, size, dst| Command::BufferRead { buffer, offset, size, dst };
    let create4 = [Command::BufferCreate { buffer: 4 }, data(4, 12, buf::STATIC_DRAW, buf::NO_SOURCE)];
    for (command, status) in [
        (read(4, 8, 5, 1), EINVAL),
        (read(4, u32::MAX, 2, 1), EINVAL),
        (read(9, 0, 0, 1), ENOENT),
        (read(4, 0, 4, 0), EINVAL),
        (read(4, 0, 12, 1), EINVAL),
        (read(4, 0, 4, 2), EINVAL),
    ] {
        let mut exec = recording();
        create(&mut exec, 7);
        let mut commands = create4.to_vec();
        commands.push(command);
        let s = encode(&commands);
        let small = [ext(0x9000, 8)];
        let tables: &[(u32, &[Extent])] = &[(KGPU_ACCESS_READ, &src), (KGPU_ACCESS_WRITE, &small)];
        assert_eq!(run_with(&mut exec, 1, &s, tables), completion(CompletionKind::ContextLost, 7, 1, status), "{command:?}");
        assert_eq!(calls_after(&exec, 1), [Call::DestroyContext { context: 7 }], "{command:?}");
    }
}

#[test]
fn buffer_used_as_both_kinds() {
    let (other, element) = (Twin::Other, Twin::Element);
    let src = [ext(0x3000, 64)];
    let mut exec = recording();
    create(&mut exec, 7);
    // An array reads the other-data twin, which the store already has.
    let s = encode(&[Command::BufferCreate { buffer: 4 }, data(4, 12, buf::STATIC_DRAW, 0), Command::AttribPointer(pointer(2, 4))]);
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(
        calls_after(&exec, 1),
        [
            Call::CreateBuffer { context: 7, buffer: 4, twin: other },
            Call::BufferData { context: 7, buffer: 4, twin: other, size: 12, usage: buf::STATIC_DRAW, src: Some(vec![ext(0x3000, 12)]) },
            Call::AttribPointer { context: 7, pointer: pointer(2, 4) },
        ]
    );
    // The same buffer as indices too: an element twin seeded from it.
    let before = exec.backend().calls.len();
    assert_eq!(exec.ensure_twin(7, 4, element), Ok(()));
    assert_eq!(
        calls_after(&exec, before),
        [
            Call::CreateBuffer { context: 7, buffer: 4, twin: element },
            Call::SeedBuffer { context: 7, buffer: 4, from: other, size: 12, usage: buf::STATIC_DRAW },
        ]
    );
    // The other way round: a buffer first used for indices (here before
    // it has a store) keeps its data in the element twin alone, and an
    // array then seeds the other-data twin from it.
    let before = exec.backend().calls.len();
    let s = encode(&[Command::BufferCreate { buffer: 6 }]);
    assert_eq!(run_with(&mut exec, 2, &s, &[]), completion(CompletionKind::Retired, 7, 2, 0));
    assert_eq!(exec.ensure_twin(7, 6, element), Ok(()));
    let s = encode(&[data(6, 4, buf::STREAM_DRAW, 0), Command::AttribPointer(pointer(0, 6))]);
    assert_eq!(run_with(&mut exec, 3, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 3, 0));
    assert_eq!(
        calls_after(&exec, before),
        [
            // An empty store has nothing to seed.
            Call::CreateBuffer { context: 7, buffer: 6, twin: element },
            Call::BufferData { context: 7, buffer: 6, twin: element, size: 4, usage: buf::STREAM_DRAW, src: Some(vec![ext(0x3000, 4)]) },
            Call::CreateBuffer { context: 7, buffer: 6, twin: other },
            Call::SeedBuffer { context: 7, buffer: 6, from: element, size: 4, usage: buf::STREAM_DRAW },
            Call::AttribPointer { context: 7, pointer: pointer(0, 6) },
        ]
    );
    // A refused seed faults the stream that needed it.
    let mut exec = recording();
    create(&mut exec, 7);
    exec.backend_mut().seed_result = Err(EIO);
    assert_eq!(run_with(&mut exec, 1, &encode(&[Command::BufferCreate { buffer: 1 }]), &[]), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(exec.ensure_twin(7, 1, element), Ok(()));
    let s = encode(&[data(1, 4, buf::STREAM_DRAW, buf::NO_SOURCE), Command::AttribPointer(pointer(0, 1))]);
    assert_eq!(run_with(&mut exec, 2, &s, &[]), completion(CompletionKind::ContextLost, 7, 2, EIO));
}

#[test]
fn vertex_records_follow_webgl() {
    let base = pointer(0, 1);
    let with = |p: AttribPointer| encode(&[Command::BufferCreate { buffer: 1 }, Command::AttribPointer(p)]);
    for (p, status) in [
        (AttribPointer { index: vtx::MAX_ATTRIBS, ..base }, EINVAL),
        (AttribPointer { size: 0, ..base }, EINVAL),
        (AttribPointer { size: 5, ..base }, EINVAL),
        (AttribPointer { type_: vtx::FIXED, ..base }, EINVAL),
        (AttribPointer { type_: 0x140D, ..base }, EINVAL),
        (AttribPointer { type_: vtx::INT_2_10_10_10_REV, size: 3, ..base }, EINVAL),
        (AttribPointer { type_: vtx::HALF_FLOAT, offset: 1, ..base }, EINVAL),
        (AttribPointer { type_: vtx::UNSIGNED_INT_2_10_10_10_REV, size: 4, stride: 6, ..base }, EINVAL),
        (AttribPointer { stride: 256, type_: vtx::UNSIGNED_BYTE, ..base }, EINVAL),
        (AttribPointer { stride: -4, ..base }, EINVAL),
        (AttribPointer { stride: 6, ..base }, EINVAL),
        (AttribPointer { offset: 2, ..base }, EINVAL),
        (AttribPointer { offset: 1, type_: vtx::SHORT, ..base }, EINVAL),
        (AttribPointer { buffer: 2, ..base }, ENOENT),
        (AttribPointer { buffer: 0, ..base }, ENOENT),
    ] {
        assert_faults_before_running(&with(p), status);
    }
    assert_faults_before_running(&encode(&[Command::AttribEnable { index: vtx::MAX_ATTRIBS, enabled: true }]), EINVAL);
    assert_faults_before_running(&encode(&[Command::AttribCurrent { index: vtx::MAX_ATTRIBS, value: [0.0; 4] }]), EINVAL);
    // At the limits, and a pointer to a buffer destroyed later in the
    // stream: WebGL keeps the array's own reference.
    for p in [
        AttribPointer { stride: 255, type_: vtx::UNSIGNED_BYTE, ..base },
        AttribPointer { offset: 2, type_: vtx::SHORT, stride: 254, ..base },
        AttribPointer { index: vtx::MAX_ATTRIBS - 1, size: 1, normalized: true, ..base },
        AttribPointer { type_: vtx::HALF_FLOAT, offset: 2, stride: 6, size: 3, ..base },
        AttribPointer { type_: vtx::INT_2_10_10_10_REV, size: 4, normalized: true, stride: 4, ..base },
        AttribPointer { type_: vtx::UNSIGNED_INT, size: 2, offset: 4, ..base },
    ] {
        let mut exec = recording();
        create(&mut exec, 7);
        let s = encode(&[Command::BufferCreate { buffer: 1 }, Command::AttribPointer(p), Command::BufferDestroy { buffer: 1 }]);
        assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0), "{p:?}");
    }
    // ES 3.0's types are newer than a version 23 stream.
    for type_ in vtx::ES3_TYPES {
        let p = AttribPointer { type_, size: 4, ..base };
        let mut old = with(p);
        old[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
        assert_faults_before_running(&old, EINVAL);
    }
}

#[test]
fn disabled_array_uses_current_value() {
    // The executor applies enables and current values as sent; a disabled
    // array's draws read the current value.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[
        Command::BufferCreate { buffer: 1 },
        Command::AttribPointer(pointer(3, 1)),
        Command::AttribEnable { index: 3, enabled: true },
        Command::AttribEnable { index: 3, enabled: false },
        Command::AttribCurrent { index: 3, value: [0.25, 0.5, -2.0, 1.0] },
    ]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(
        calls_after(&exec, 1),
        [
            Call::CreateBuffer { context: 7, buffer: 1, twin: Twin::Other },
            Call::AttribPointer { context: 7, pointer: pointer(3, 1) },
            Call::AttribEnable { context: 7, index: 3, enabled: true },
            Call::AttribEnable { context: 7, index: 3, enabled: false },
            Call::AttribCurrent { context: 7, index: 3, value: [0.25, 0.5, -2.0, 1.0] },
        ]
    );
}

/// A program's sources at 0x100 and 0x200 of the recording backend's
/// guest memory, and its interface table at 0x400, as entries 0, 1 and 2.
fn program_memory(exec: &mut Executor<RecordingBackend>, attributes: &[(u32, &str)], uniforms: &[(u32, &str, u32)]) -> [Extent; 3] {
    program_memory_capturing(exec, attributes, uniforms, &[])
}

/// `program_memory` with a table that also names captured varyings.
fn program_memory_capturing(
    exec: &mut Executor<RecordingBackend>,
    attributes: &[(u32, &str)],
    uniforms: &[(u32, &str, u32)],
    varyings: &[&str],
) -> [Extent; 3] {
    let len = kgpu_stream::prog::interface_len(attributes, uniforms, varyings, &[]).unwrap();
    let guest = &mut exec.backend_mut().guest;
    guest.resize(0x400 + len, 0);
    guest[0x100..0x108].copy_from_slice(b"vertex!!");
    guest[0x200..0x206].copy_from_slice(b"frag!!");
    kgpu_stream::prog::write_interface(&mut guest[0x400..0x400 + len], attributes, uniforms, varyings, &[]);
    [ext(0x100, 8), ext(0x200, 6), ext(0x400, len as u32)]
}

fn create_program(program: u32, attributes: u32, uniforms: u32) -> Command {
    capturing_program(program, attributes, uniforms, 0, 0)
}

/// `create_program` of a program capturing `varyings` in `mode`: a
/// `ProgramCreateEs3` record unless both are 0.
fn capturing_program(program: u32, attributes: u32, uniforms: u32, varyings: u32, mode: u32) -> Command {
    Command::ProgramCreate(kgpu_stream::ProgramCreate {
        program,
        vertex: 0,
        fragment: 1,
        interface: 2,
        attributes,
        uniforms,
        varyings,
        mode,
        blocks: 0,
    })
}

fn run_program(exec: &mut Executor<RecordingBackend>, seqno: u64, commands: &[Command], memory: &[Extent; 3]) -> Completion {
    let s = encode(commands);
    let tables: &[(u32, &[Extent])] =
        &[(KGPU_ACCESS_READ, &memory[0..1]), (KGPU_ACCESS_READ, &memory[1..2]), (KGPU_ACCESS_READ, &memory[2..3])];
    run_with(exec, seqno, &s, tables)
}

#[test]
fn use_and_destroy_lifecycle() {
    // A program is created from its sources and interface, made the
    // context's program, and destroyed once no longer in use; the backend
    // gets the names the table holds, read once into executor memory.
    let mut exec = recording();
    create(&mut exec, 7);
    let attributes = [(0, "_kpos"), (3, "_ga3")];
    let uniforms = [(0, "_ku", uni::FLOAT), (2, "_kl[1]._kk", uni::FLOAT)];
    let memory = program_memory(&mut exec, &attributes, &uniforms);
    let commands = [create_program(5, 2, 2), Command::ProgramUse { program: 5 }];
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::Retired, 7, 1, 0));
    let owned = |pairs: &[(u32, &str)]| pairs.iter().map(|&(l, n)| (l, n.to_string())).collect::<Vec<_>>();
    assert_eq!(
        calls_after(&exec, 1),
        [
            Call::CreateProgram {
                context: 7,
                program: 5,
                vertex: vec![ext(0x100, 8)],
                fragment: vec![ext(0x200, 6)],
                attributes: owned(&attributes),
                uniforms: uniforms.iter().map(|&(l, n, _)| (l, n.to_string())).collect(),
                varyings: vec![],
                mode: 0,
                blocks: vec![],
            },
            Call::UseProgram { context: 7, program: 5 },
        ]
    );
    // The program in use cannot be destroyed; with none in use it can,
    // and its name is free again.
    let before = exec.backend().calls.len();
    let commands = [Command::ProgramUse { program: 0 }, Command::ProgramDestroy { program: 5 }, create_program(5, 2, 2)];
    assert_eq!(run_program(&mut exec, 2, &commands, &memory), completion(CompletionKind::Retired, 7, 2, 0));
    assert!(matches!(
        calls_after(&exec, before),
        [Call::UseProgram { program: 0, .. }, Call::DestroyProgram { context: 7, program: 5 }, Call::CreateProgram { program: 5, .. }]
    ));
    for (commands, status) in [
        (vec![Command::ProgramUse { program: 5 }, Command::ProgramDestroy { program: 5 }], EBUSY),
        (vec![Command::ProgramDestroy { program: 6 }], ENOENT),
        (vec![Command::ProgramUse { program: 6 }], ENOENT),
        (vec![create_program(5, 2, 2)], EEXIST),
        (vec![create_program(0, 2, 2)], EINVAL),
    ] {
        let mut exec = recording();
        create(&mut exec, 7);
        let memory = program_memory(&mut exec, &attributes, &uniforms);
        assert_eq!(run_program(&mut exec, 1, &[create_program(5, 2, 2)], &memory), completion(CompletionKind::Retired, 7, 1, 0));
        let before = exec.backend().calls.len();
        assert_eq!(run_program(&mut exec, 2, &commands, &memory), completion(CompletionKind::ContextLost, 7, 2, status), "{commands:?}");
        assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }], "{commands:?}");
    }
    // Destroying the context releases its programs with it.
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &attributes, &uniforms);
    assert_eq!(run_program(&mut exec, 1, &[create_program(5, 2, 2)], &memory), completion(CompletionKind::Retired, 7, 1, 0));
    exec.answer(&control(SubmissionKind::ContextDestroy, 7), &[]);
    assert_eq!(calls_after(&exec, exec.backend().calls.len() - 1), [Call::DestroyContext { context: 7 }]);
}

#[test]
fn malformed_program_records_fault_before_running() {
    // The interface table is checked in executor memory before anything
    // runs: counts that disagree with it, a name it refuses, and a table
    // or source that is not a READ entry each fault the context.
    let attributes = [(1, "_ka")];
    let uniforms = [(0, "_ku", uni::FLOAT)];
    for (command, memory_edit, status) in [
        (create_program(5, 2, 1), None, EINVAL),
        (create_program(5, 1, 1), Some((0x400 + 16, b' ')), EINVAL),
        (create_program(5, 17, 0), None, EINVAL),
        (
            Command::ProgramCreate(kgpu_stream::ProgramCreate {
                program: 5, vertex: 3, fragment: 1, interface: 2, attributes: 1, uniforms: 1, varyings: 0, mode: 0,
                blocks: 0,
            }),
            None,
            EINVAL,
        ),
    ] {
        let mut exec = recording();
        create(&mut exec, 7);
        let memory = program_memory(&mut exec, &attributes, &uniforms);
        if let Some((at, byte)) = memory_edit {
            exec.backend_mut().guest[at] = byte;
        }
        // A first record that runs if the stream does: nothing may.
        let commands = [Command::BufferCreate { buffer: 1 }, command];
        let before = exec.backend().calls.len();
        assert_eq!(
            run_program(&mut exec, 1, &commands, &memory),
            completion(CompletionKind::ContextLost, 7, 1, status),
            "{command:?}"
        );
        assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }], "{command:?}");
    }
    // The table limit: MAX_PROGRAMS live programs, then ENOSPC.
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &attributes, &uniforms);
    let full: Vec<Command> = (1..=kgpu_stream::prog::MAX_PROGRAMS as u32).map(|p| create_program(p, 1, 1)).collect();
    let mut seqno = 0;
    for chunk in full.chunks(100) {
        seqno += 1;
        assert_eq!(run_program(&mut exec, seqno, chunk, &memory), completion(CompletionKind::Retired, 7, seqno, 0));
    }
    let next = kgpu_stream::prog::MAX_PROGRAMS as u32 + 1;
    let last = run_program(&mut exec, seqno + 1, &[create_program(next, 1, 1)], &memory);
    assert_eq!(last, completion(CompletionKind::ContextLost, 7, seqno + 1, ENOSPC));
}

#[test]
fn feedback_programs_give_the_backend_their_varyings() {
    // A ProgramCreateEs3 record's table names the captured varyings
    // after its uniforms; the backend gets them, in capture order, with
    // the buffer mode, to set before the link.
    use kgpu_stream::prog::{INTERLEAVED_ATTRIBS, SEPARATE_ATTRIBS};
    let attributes = [(0, "_kpos")];
    let uniforms = [(0, "_ku", uni::FLOAT)];
    let varyings = ["gl_Position", "_kv", "_ka[2]"];
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory_capturing(&mut exec, &attributes, &uniforms, &varyings);
    let commands = [capturing_program(5, 1, 1, 3, INTERLEAVED_ATTRIBS), Command::ProgramUse { program: 5 }];
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(
        calls_after(&exec, 1)[0],
        Call::CreateProgram {
            context: 7,
            program: 5,
            vertex: vec![ext(0x100, 8)],
            fragment: vec![ext(0x200, 6)],
            attributes: vec![(0, "_kpos".to_string())],
            uniforms: vec![(0, "_ku".to_string())],
            varyings: varyings.iter().map(|v| v.to_string()).collect(),
            mode: INTERLEAVED_ATTRIBS,
            blocks: vec![],
        }
    );
    // Separate buffers take at most MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS
    // varyings; a count the table does not hold, or a name it refuses,
    // faults before anything runs.
    let five = ["_ka", "_kb", "_kc", "_kd", "_ke"];
    for (names, command, edit) in [
        (&five[..], capturing_program(5, 1, 1, 5, SEPARATE_ATTRIBS), None),
        (&five[..4], capturing_program(5, 1, 1, 4, SEPARATE_ATTRIBS), Some(b'-')),
        (&varyings[..2], capturing_program(5, 1, 1, 3, INTERLEAVED_ATTRIBS), None),
        (&varyings[..], capturing_program(5, 1, 1, 65, INTERLEAVED_ATTRIBS), None),
    ] {
        let mut exec = recording();
        create(&mut exec, 7);
        let memory = program_memory_capturing(&mut exec, &attributes, &uniforms, names);
        if let Some(byte) = edit {
            // The first varying's name, the last name in the table but
            // for those after it.
            let len = memory[2].len as usize;
            let tail: usize = names[1..].iter().map(|n| n.len() + 1).sum();
            let at = 0x400 + len - tail - names[0].len() - 1;
            exec.backend_mut().guest[at] = byte;
        }
        let before = exec.backend().calls.len();
        let commands = [Command::BufferCreate { buffer: 1 }, command];
        assert_eq!(
            run_program(&mut exec, 1, &commands, &memory),
            completion(CompletionKind::ContextLost, 7, 1, EINVAL),
            "{command:?}"
        );
        assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }], "{command:?}");
    }
    // A version 23 stream cannot carry one.
    let mut old = encode(&[capturing_program(5, 1, 1, 1, SEPARATE_ATTRIBS)]);
    old[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
    assert_faults_before_running(&old, EPROTO);
}

#[test]
fn webgl_link_failure_faults_with_eproto() {
    // A program the platform refuses to compile or link is a driver
    // defect the guest cannot be told about in GL terms: the context
    // faults with EPROTO. On a lost renderer it is the loss (EIO).
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &[], &[]);
    exec.backend_mut().create_program_result = Err(EIO);
    let commands = [create_program(5, 0, 0), Command::ProgramUse { program: 5 }];
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::ContextLost, 7, 1, EPROTO));
    assert!(matches!(calls_after(&exec, 1), [Call::CreateProgram { .. }, Call::DestroyContext { context: 7 }]));
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &[], &[]);
    exec.backend_mut().create_program_result = Err(EIO);
    exec.backend_mut().lose_on_create_program = true;
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::ContextLost, 7, 1, EIO));
}

#[test]
fn interface_bytes_are_bounded_per_stream() {
    // Each table is copied into executor memory and kept until the stream
    // has run, so the bound is per stream, not per table: many records
    // naming one large entry would otherwise fill executor memory.
    use kgpu_stream::prog::{MAX_INTERFACE_BYTES, MAX_STREAM_INTERFACE_BYTES};
    let attributes = [(1, "_ka")];
    let uniforms = [(0, "_ku", uni::FLOAT)];
    // A table entry of `len` bytes, the table at its start.
    let memory_of = |exec: &mut Executor<RecordingBackend>, len: usize| {
        let mut memory = program_memory(exec, &attributes, &uniforms);
        exec.backend_mut().guest.resize(0x400 + len, 0);
        memory[2] = ext(0x400, len as u32);
        memory
    };
    let half = MAX_STREAM_INTERFACE_BYTES / 2;
    // Two half-limit tables fit one stream; a third does not, and faults
    // before anything runs.
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = memory_of(&mut exec, half);
    let two = [create_program(1, 1, 1), create_program(2, 1, 1)];
    assert_eq!(run_program(&mut exec, 1, &two, &memory), completion(CompletionKind::Retired, 7, 1, 0));
    let before = exec.backend().calls.len();
    let three = [create_program(3, 1, 1), create_program(4, 1, 1), create_program(5, 1, 1)];
    assert_eq!(run_program(&mut exec, 2, &three, &memory), completion(CompletionKind::ContextLost, 7, 2, EINVAL));
    assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }]);
    // Many records naming one table: refused the same way.
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = memory_of(&mut exec, 64 << 10);
    let many: Vec<Command> = (1..=64).map(|p| create_program(p, 1, 1)).collect();
    let before = exec.backend().calls.len();
    assert_eq!(run_program(&mut exec, 1, &many, &memory), completion(CompletionKind::ContextLost, 7, 1, EINVAL));
    assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }]);
    // One table past MAX_INTERFACE_BYTES.
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = memory_of(&mut exec, MAX_INTERFACE_BYTES + 1);
    assert_eq!(run_program(&mut exec, 1, &[create_program(1, 1, 1)], &memory), completion(CompletionKind::ContextLost, 7, 1, EINVAL));
    // A table the backend cannot read (outside the memory group's
    // backing) faults with the backend's errno before anything runs.
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &attributes, &uniforms);
    exec.backend_mut().guest.truncate(0x400);
    let before = exec.backend().calls.len();
    // (`Clear` would fault planning here: no surface is bound.)
    let commands = [Command::BufferCreate { buffer: 1 }, create_program(1, 1, 1)];
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::ContextLost, 7, 1, -14));
    assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }]);
}

fn uniform(program: u32, location: u32, count: u32, type_: u32, src: u32, values: &[u32]) -> Command {
    let mut data = [0; kgpu_stream::uni::MAX_INLINE as usize];
    if src == kgpu_stream::uni::INLINE {
        data[..values.len()].copy_from_slice(values);
    }
    Command::UniformData(kgpu_stream::UniformData { program, location, count, type_, src, data, src_offset: 0 })
}

#[test]
fn uniform_data_uploads_inline_and_staged() {
    // An upload names a live program and locations its interface table
    // holds; its values reach the backend as words in executor memory,
    // inline from the record or read once from a READ entry.
    use kgpu_stream::uni::{FLOAT_MAT4, FLOAT_VEC4, INLINE, SAMPLER_2D};
    let mut exec = recording();
    create(&mut exec, 7);
    let uniforms = [(0, "_ku", uni::FLOAT_VEC4), (1, "_km[0]", uni::FLOAT_MAT4), (2, "_km[1]", uni::FLOAT_MAT4), (4, "_ks", uni::SAMPLER_2D)];
    let memory = program_memory(&mut exec, &[], &uniforms);
    // 32 words at 0x800, entry 3.
    let words: Vec<u32> = (0..32).map(|i| (i as f32).to_bits()).collect();
    let guest = &mut exec.backend_mut().guest;
    guest.resize(0x900, 0);
    for (i, w) in words.iter().enumerate() {
        guest[0x800 + 4 * i..0x804 + 4 * i].copy_from_slice(&w.to_le_bytes());
    }
    let staged = [ext(0x800, 128)];
    let commands = [
        create_program(5, 0, 4),
        uniform(5, 0, 1, FLOAT_VEC4, INLINE, &words[..4]),
        uniform(5, 1, 2, FLOAT_MAT4, 3, &[]),
        uniform(5, 4, 1, SAMPLER_2D, INLINE, &[3]),
    ];
    let s = encode(&commands);
    let tables: &[(u32, &[Extent])] = &[
        (KGPU_ACCESS_READ, &memory[0..1]),
        (KGPU_ACCESS_READ, &memory[1..2]),
        (KGPU_ACCESS_READ, &memory[2..3]),
        (KGPU_ACCESS_READ, &staged),
    ];
    assert_eq!(run_with(&mut exec, 1, &s, tables), completion(CompletionKind::Retired, 7, 1, 0));
    let calls = calls_after(&exec, 1);
    assert!(matches!(calls[0], Call::CreateProgram { program: 5, .. }));
    assert_eq!(
        calls[1..],
        [
            Call::Uniform { context: 7, program: 5, location: 0, count: 1, type_: FLOAT_VEC4, values: words[..4].to_vec() },
            Call::Uniform { context: 7, program: 5, location: 1, count: 2, type_: FLOAT_MAT4, values: words.clone() },
            Call::Uniform { context: 7, program: 5, location: 4, count: 1, type_: SAMPLER_2D, values: vec![3] },
        ]
    );
    // A later stream uploads to the program its table named before.
    let before = exec.backend().calls.len();
    let s = encode(&[uniform(5, 2, 1, FLOAT_MAT4, INLINE, &words[..16])]);
    assert_eq!(run_with(&mut exec, 2, &s, &[]), completion(CompletionKind::Retired, 7, 2, 0));
    assert_eq!(calls_after(&exec, before).len(), 1);
}

#[test]
fn es3_uniform_types_need_a_version_24_stream() {
    // OpenGL ES 3.0's unsigned and non-square matrix uniforms upload as any
    // other type does, in a version 24 stream; a version 23 stream, which
    // only a driver without them writes, may not name them.
    use kgpu_stream::uni::{FLOAT_MAT2x3, INLINE, UNSIGNED_INT_VEC2};
    let uniforms = [(0, "_ku", UNSIGNED_INT_VEC2), (1, "_km", FLOAT_MAT2x3)];
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &[], &uniforms);
    let matrix: Vec<u32> = (1..=6).map(|i| (i as f32).to_bits()).collect();
    let commands = [
        create_program(5, 0, 2),
        uniform(5, 0, 1, UNSIGNED_INT_VEC2, INLINE, &[7, u32::MAX]),
        uniform(5, 1, 1, FLOAT_MAT2x3, INLINE, &matrix),
    ];
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(
        calls_after(&exec, 1)[1..],
        [
            Call::Uniform {
                context: 7,
                program: 5,
                location: 0,
                count: 1,
                type_: UNSIGNED_INT_VEC2,
                values: vec![7, u32::MAX],
            },
            Call::Uniform { context: 7, program: 5, location: 1, count: 1, type_: FLOAT_MAT2x3, values: matrix },
        ]
    );

    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &[], &uniforms);
    let mut s = encode(&[create_program(5, 0, 2)]);
    s[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
    let tables: &[(u32, &[Extent])] =
        &[(KGPU_ACCESS_READ, &memory[0..1]), (KGPU_ACCESS_READ, &memory[1..2]), (KGPU_ACCESS_READ, &memory[2..3])];
    assert_eq!(run_with(&mut exec, 1, &s, tables), completion(CompletionKind::ContextLost, 7, 1, EINVAL));
}

#[test]
fn malformed_uniform_data_faults_before_running() {
    // Each upload is checked before anything runs: a live program, a
    // uniform type, a count of elements whose every location the
    // program's interface table holds, and values inline exactly when
    // they fit the record, else in a READ entry holding them.
    use kgpu_stream::uni::{FLOAT, FLOAT_MAT4, FLOAT_VEC4, INLINE, SAMPLER_2D};
    let mut stray = [0u32; uni::MAX_INLINE as usize];
    stray[4] = 1;
    let stray = Command::UniformData(kgpu_stream::UniformData { program: 5, location: 0, count: 1, type_: FLOAT_VEC4, src: INLINE, data: stray, src_offset: 0 });
    let uniforms = [(0, "_ku", uni::FLOAT_VEC4), (1, "_km[0]", uni::FLOAT_MAT4), (2, "_km[1]", uni::FLOAT_MAT4), (4, "_ks", uni::SAMPLER_2D)];
    let small = [ext(0x800, 64)];
    let write = [ext(0x800, 128)];
    for (upload, entry, status) in [
        (uniform(6, 0, 1, FLOAT_VEC4, INLINE, &[0; 4]), (KGPU_ACCESS_READ, &small[..]), ENOENT),
        (uniform(5, 0, 1, 0x1405, INLINE, &[0]), (KGPU_ACCESS_READ, &small), EINVAL),
        (uniform(5, 0, 0, FLOAT_VEC4, INLINE, &[]), (KGPU_ACCESS_READ, &small), EINVAL),
        (uniform(5, 3, 1, FLOAT, INLINE, &[0]), (KGPU_ACCESS_READ, &small), EINVAL),
        (uniform(5, 1, 3, FLOAT_VEC4, INLINE, &[0; 12]), (KGPU_ACCESS_READ, &small), EINVAL),
        (uniform(5, 4096, 1, FLOAT, INLINE, &[0]), (KGPU_ACCESS_READ, &small), EINVAL),
        (uniform(5, 1, 2, FLOAT_MAT4, INLINE, &[0; 16]), (KGPU_ACCESS_READ, &small), EINVAL),
        (uniform(5, 0, 1, FLOAT_VEC4, 3, &[]), (KGPU_ACCESS_READ, &small), EINVAL),
        (uniform(5, 1, 2, FLOAT_MAT4, 3, &[]), (KGPU_ACCESS_READ, &small), EINVAL),
        (uniform(5, 1, 2, FLOAT_MAT4, 3, &[]), (KGPU_ACCESS_WRITE, &write), EINVAL),
        (uniform(5, 1, 2, FLOAT_MAT4, 4, &[]), (KGPU_ACCESS_READ, &write), EINVAL),
        // Version 13: the type the table gives each location.
        (uniform(5, 0, 1, FLOAT, INLINE, &[0]), (KGPU_ACCESS_READ, &small), EINVAL),
        (uniform(5, 4, 1, FLOAT, INLINE, &[0]), (KGPU_ACCESS_READ, &small), EINVAL),
        // A sampler unit WebGL refuses, a word the record does not use.
        (uniform(5, 4, 1, SAMPLER_2D, INLINE, &[32]), (KGPU_ACCESS_READ, &small), EINVAL),
        (stray, (KGPU_ACCESS_READ, &small), EINVAL),
    ] {
        let mut exec = recording();
        create(&mut exec, 7);
        let memory = program_memory(&mut exec, &[], &uniforms);
        exec.backend_mut().guest.resize(0x900, 0);
        assert_eq!(run_program(&mut exec, 1, &[create_program(5, 0, 4)], &memory), completion(CompletionKind::Retired, 7, 1, 0));
        let before = exec.backend().calls.len();
        let s = encode(&[Command::BufferCreate { buffer: 1 }, upload]);
        let tables: &[(u32, &[Extent])] =
            &[(KGPU_ACCESS_READ, &memory[0..1]), (KGPU_ACCESS_READ, &memory[1..2]), (KGPU_ACCESS_READ, &memory[2..3]), entry];
        assert_eq!(run_with(&mut exec, 2, &s, tables), completion(CompletionKind::ContextLost, 7, 2, status), "{upload:?}");
        assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }], "{upload:?}");
    }
    // A program created and destroyed in the stream: its locations are
    // known from its table, and gone with it.
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &[], &uniforms);
    let commands = [
        create_program(5, 0, 4),
        uniform(5, 4, 1, SAMPLER_2D, INLINE, &[31]),
        Command::ProgramDestroy { program: 5 },
        create_program(5, 0, 1),
        uniform(5, 4, 1, SAMPLER_2D, INLINE, &[0]),
    ];
    let before = exec.backend().calls.len();
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::ContextLost, 7, 1, EINVAL));
    assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }]);
}

#[test]
fn a_refused_uniform_upload_faults_its_context_with_eproto() {
    // An error WebGL leaves after an upload would stay pending in the GL
    // context all kgpu contexts share; the backend reports it, and the
    // uploading context faults alone.
    use kgpu_stream::uni::{FLOAT, INLINE};
    let mut exec = recording();
    create(&mut exec, 7);
    create(&mut exec, 8);
    let uniforms = [(0, "_ku", FLOAT)];
    let memory = program_memory(&mut exec, &[], &uniforms);
    assert_eq!(run_program(&mut exec, 1, &[create_program(5, 0, 1)], &memory), completion(CompletionKind::Retired, 7, 1, 0));
    exec.backend_mut().uniform_result = Err(EINVAL);
    let s = encode(&[uniform(5, 0, 1, FLOAT, INLINE, &[0])]);
    assert_eq!(run_with(&mut exec, 2, &s, &[]), completion(CompletionKind::ContextLost, 7, 2, EPROTO));
    exec.backend_mut().uniform_result = Ok(());
    let s = encode_for(8, &[Command::BufferCreate { buffer: 1 }]);
    assert_eq!(run(&mut exec, 8, 1, &s), completion(CompletionKind::Retired, 8, 1, 0));
}

#[test]
fn a_context_past_the_ceiling_is_lost_before_the_backend_makes_it() {
    // Ruling F9: a new context's entry is accounted before the backend
    // creates anything. With no room, it is lost at once with ENOMEM, the
    // renderer never sees it, and its destroy is still answered.
    let mut exec = recording();
    exec.set_ceiling(1);
    assert_eq!(create(&mut exec, 7), completion(CompletionKind::ContextLost, 7, 0, ENOMEM));
    assert!(!exec.backend().calls.iter().any(|c| matches!(c, Call::CreateContext { .. })));
    assert_eq!(exec.persistent_bytes(), 0);
    // The kernel's view (R4): a lost entry until its destroy; a second
    // create of the id is still a disagreement.
    assert_eq!(create(&mut exec, 7).kind, CompletionKind::ContextLost);
}

#[test]
fn persistent_tables_are_bounded_across_contexts() {
    // Ruling F9: every context's tables together stay under the ceiling.
    // A context near it leaves another working; a stream that would pass
    // it faults its own context alone, with ENOMEM, before anything runs.
    let mut exec = recording();
    exec.set_ceiling(64 << 10);
    create(&mut exec, 7);
    create(&mut exec, 8);
    let base = exec.persistent_bytes();
    // Context 7 creates buffers until about 6 KiB of the ceiling are left.
    let mut name = 1;
    let mut seqno = 1;
    while exec.persistent_bytes() + (8 << 10) < 64 << 10 {
        let commands: Vec<Command> = (name..name + 32).map(|buffer| Command::BufferCreate { buffer }).collect();
        name += 32;
        assert_eq!(run(&mut exec, 7, seqno, &encode_for(7, &commands)), completion(CompletionKind::Retired, 7, seqno, 0));
        seqno += 1;
    }
    let near = exec.persistent_bytes();
    assert!(near > base + (48 << 10), "{near}");
    // Context 8 still works.
    assert_eq!(
        run(&mut exec, 8, 1, &encode_for(8, &[Command::TextureCreate { texture: 1, target: tex::TEXTURE_2D }])),
        completion(CompletionKind::Retired, 8, 1, 0)
    );
    // Context 7's next 256 buffers would pass the ceiling: it faults, runs
    // nothing, and its bytes are released.
    let before = exec.backend().calls.len();
    let commands: Vec<Command> = (name..name + 256).map(|buffer| Command::BufferCreate { buffer }).collect();
    assert_eq!(run(&mut exec, 7, seqno, &encode_for(7, &commands)), completion(CompletionKind::ContextLost, 7, seqno, ENOMEM));
    assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }]);
    assert!(exec.persistent_bytes() < base, "context 7's tables are released");
    // Context 8 is unaffected.
    assert_eq!(
        run(&mut exec, 8, 2, &encode_for(8, &[Command::TextureDestroy { texture: 1 }])),
        completion(CompletionKind::Retired, 8, 2, 0)
    );
}

fn encode_for(context: u32, commands: &[Command]) -> Vec<u8> {
    stream(context, |e| commands.iter().for_each(|c| e.command(c).unwrap()))
}

/// Context 7 with surface 1 (4x4) bound, buffer 2 holding 8 bytes, and
/// program 5 (one uniform) in use, set up by stream 1.
fn draw_ready() -> Executor<RecordingBackend> {
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &[(0, "_kpos")], &[(0, "_ks", uni::SAMPLER_2D)]);
    let commands = [
        Command::SurfaceCreate { surface: 1, width: 4, height: 4, depth_bits: 0, stencil_bits: 0, format: 0 },
        Command::SurfaceBind { surface: 1 },
        create_program(5, 1, 1),
        Command::ProgramUse { program: 5 },
        Command::BufferCreate { buffer: 2 },
        Command::BufferData { buffer: 2, size: 8, usage: buf::STATIC_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 },
        Command::TextureCreate { texture: 3, target: tex::TEXTURE_2D },
    ];
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::Retired, 7, 1, 0));
    exec
}

#[test]
fn uniform_buffer_bindings_serve_the_next_draw_only() {
    use kgpu_stream::draw;
    let mut exec = draw_ready();
    let before = exec.backend().calls.len();
    let tri = Command::Draw { mode: draw::TRIANGLES, first: 0, count: 3 };
    let bind = |index, buffer, offset, size| Command::UniformBufferBind { index, buffer, offset, size };
    let call = |index, buffer, offset, size| Call::UniformBuffer { context: 7, index, buffer, offset, size };
    let element = Command::BufferData {
        buffer: 4,
        size: 512,
        usage: buf::STATIC_DRAW,
        src: buf::NO_SOURCE,
        target: buf::ELEMENT_ARRAY_BUFFER,
        src_offset: 0,
    };
    let commands = [
        Command::BufferCreate { buffer: 4 },
        element,
        bind(0, 2, 0, 8),
        bind(23, 4, 256, 256),
        tri,
        // Nothing stays bound for a later draw.
        tri,
        // A binding no draw follows is undone at the run's end.
        bind(5, 2, 0, 4),
    ];
    assert_eq!(run(&mut exec, 7, 2, &encode(&commands)), completion(CompletionKind::Retired, 7, 2, 0));
    assert_eq!(
        calls_after(&exec, before),
        [
            Call::CreateBuffer { context: 7, buffer: 4, twin: Twin::Element },
            Call::BufferData {
                context: 7,
                buffer: 4,
                twin: Twin::Element,
                size: 512,
                usage: buf::STATIC_DRAW,
                src: None,
            },
            call(0, 2, 0, 8),
            // A block reads the other-data twin, seeded from the element
            // one (Ruling S15).
            Call::CreateBuffer { context: 7, buffer: 4, twin: Twin::Other },
            Call::SeedBuffer { context: 7, buffer: 4, from: Twin::Element, size: 512, usage: buf::STATIC_DRAW },
            call(23, 4, 256, 256),
            Call::Draw { context: 7, mode: draw::TRIANGLES, first: 0, count: 3 },
            call(0, 0, 0, 0),
            call(23, 0, 0, 0),
            Call::Draw { context: 7, mode: draw::TRIANGLES, first: 0, count: 3 },
            call(5, 2, 0, 4),
            call(5, 0, 0, 0),
        ]
    );
    // Each malformed binding faults before anything runs: a point past
    // MAX_UNIFORM_BUFFER_BINDINGS, an offset off the alignment, an empty
    // range, one past the store, and an unknown buffer.
    for (command, status) in [
        (bind(24, 2, 0, 8), EINVAL),
        (bind(0, 8, 128, 4), EINVAL),
        (bind(0, 2, 0, 0), EINVAL),
        (bind(0, 2, 0, 9), EINVAL),
        (bind(0, 8, 256, 257), EINVAL),
        (bind(0, 9, 0, 4), ENOENT),
    ] {
        let mut exec = draw_ready();
        let before = exec.backend().calls.len();
        let s = encode(&[Command::BufferCreate { buffer: 8 }, data(8, 512, buf::STATIC_DRAW, buf::NO_SOURCE), command]);
        assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::ContextLost, 7, 2, status), "{command:?}");
        assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }], "{command:?}");
    }
}

#[test]
fn programs_give_the_backend_their_uniform_blocks() {
    // A ProgramCreateEs3 record's table names the blocks after any
    // captured varyings, in block order: the backend binds block i to
    // point i.
    let attributes = [(0, "_kpos")];
    let uniforms = [(0, "_ku", uni::FLOAT)];
    let blocks = ["_kB", "_kA[0]", "_kA[1]"];
    let ready = || {
        let mut exec = recording();
        create(&mut exec, 7);
        let len = kgpu_stream::prog::interface_len(&attributes, &uniforms, &["_kv"], &blocks).unwrap();
        let guest = &mut exec.backend_mut().guest;
        guest.resize(0x400 + len, 0);
        guest[0x100..0x108].copy_from_slice(b"vertex!!");
        guest[0x200..0x206].copy_from_slice(b"frag!!");
        kgpu_stream::prog::write_interface(&mut guest[0x400..0x400 + len], &attributes, &uniforms, &["_kv"], &blocks);
        (exec, [ext(0x100, 8), ext(0x200, 6), ext(0x400, len as u32)])
    };
    let (mut exec, memory) = ready();
    let create = |varyings, mode, blocks| {
        Command::ProgramCreate(kgpu_stream::ProgramCreate {
            program: 5,
            vertex: 0,
            fragment: 1,
            interface: 2,
            attributes: 1,
            uniforms: 1,
            varyings,
            mode,
            blocks,
        })
    };
    let interleaved = kgpu_stream::prog::INTERLEAVED_ATTRIBS;
    let retired = completion(CompletionKind::Retired, 7, 1, 0);
    assert_eq!(run_program(&mut exec, 1, &[create(1, interleaved, 3)], &memory), retired);
    assert_eq!(
        calls_after(&exec, 1),
        [Call::CreateProgram {
            context: 7,
            program: 5,
            vertex: vec![ext(0x100, 8)],
            fragment: vec![ext(0x200, 6)],
            attributes: vec![(0, "_kpos".to_string())],
            uniforms: vec![(0, "_ku".to_string())],
            varyings: vec!["_kv".to_string()],
            mode: interleaved,
            blocks: blocks.iter().map(|b| b.to_string()).collect(),
        }]
    );
    // A count the table does not hold, or past MAX_BLOCKS, faults before
    // anything runs.
    for command in [create(1, interleaved, 4), create(0, 0, kgpu_stream::prog::MAX_BLOCKS + 1)] {
        let (mut exec, memory) = ready();
        let lost = completion(CompletionKind::ContextLost, 7, 1, EINVAL);
        assert_eq!(run_program(&mut exec, 1, &[command], &memory), lost);
    }
}

#[test]
fn draw_records_follow_webgl() {
    use kgpu_stream::{DrawState, draw};
    let mut exec = draw_ready();
    let before = exec.backend().calls.len();
    // The state reaches the backend as sent: constant factors of either
    // family, mixed in the alpha pair only, which WebGL takes.
    let constants = DrawState {
        flags: draw::FLAG_BLEND,
        blend_func: [draw::CONSTANT_COLOR, draw::ONE_MINUS_CONSTANT_COLOR, draw::CONSTANT_ALPHA, draw::CONSTANT_COLOR],
        blend_color: [0.5, 0.25, 0.75, 0.125],
        ..DrawState::INITIAL
    };
    let commands = [
        Command::DrawState(constants),
        Command::TextureBind { unit: 31, target: tex::TEXTURE_2D, texture: 3 },
        Command::TextureBind { unit: 0, target: tex::TEXTURE_CUBE_MAP, texture: 0 },
        Command::Draw { mode: draw::TRIANGLES, first: 0, count: 3 },
        Command::DrawIndexed { mode: draw::TRIANGLES, count: 3, type_: draw::UNSIGNED_SHORT, buffer: 2, offset: 2 },
    ];
    assert_eq!(run(&mut exec, 7, 2, &encode(&commands)), completion(CompletionKind::Retired, 7, 2, 0));
    assert_eq!(
        calls_after(&exec, before),
        [
            Call::DrawState { context: 7, state: constants },
            Call::TextureBind { context: 7, unit: 31, target: tex::TEXTURE_2D, texture: 3 },
            Call::TextureBind { context: 7, unit: 0, target: tex::TEXTURE_CUBE_MAP, texture: 0 },
            Call::Draw { context: 7, mode: draw::TRIANGLES, first: 0, count: 3 },
            // The element twin, seeded from the other-data one (Ruling S15).
            Call::CreateBuffer { context: 7, buffer: 2, twin: Twin::Element },
            Call::SeedBuffer { context: 7, buffer: 2, from: Twin::Other, size: 8, usage: buf::STATIC_DRAW },
            Call::DrawIndexed { context: 7, mode: draw::TRIANGLES, count: 3, type_: draw::UNSIGNED_SHORT, buffer: 2, offset: 2 },
        ]
    );
    // Each malformed record faults before anything runs.
    // A constant-color factor against a constant-alpha one in the RGB
    // pair, which WebGL refuses (WebGL 1.0 §6.13): under any blend color,
    // grey too, and with blending off (the driver folds it, F12).
    let mixed = DrawState {
        flags: draw::FLAG_BLEND,
        blend_func: [draw::CONSTANT_COLOR, draw::ONE_MINUS_CONSTANT_ALPHA, draw::ONE, draw::ZERO],
        blend_color: [0.5; 4],
        ..DrawState::INITIAL
    };
    let mixed_off = DrawState { flags: 0, ..mixed };
    let mixed_reversed = DrawState { blend_func: [draw::CONSTANT_ALPHA, draw::CONSTANT_COLOR, draw::ONE, draw::ZERO], ..mixed };
    let reversed = DrawState { depth_range: [1.0, 0.0], ..DrawState::INITIAL };
    let bad_enum = DrawState { depth_func: 0x0208, ..DrawState::INITIAL };
    let no_width = DrawState { line_width: 0.0, ..DrawState::INITIAL };
    let nan_offset = DrawState { polygon_offset: [f32::NAN, 0.0], ..DrawState::INITIAL };
    let infinite_offset = DrawState { polygon_offset: [0.0, f32::INFINITY], ..DrawState::INITIAL };
    let bad_equation = DrawState { blend_equation: [draw::MAX, 0x8009], ..DrawState::INITIAL };
    let tri = |first, count| Command::Draw { mode: draw::TRIANGLES, first, count };
    let indexed = |count, type_, buffer, offset| Command::DrawIndexed { mode: draw::TRIANGLES, count, type_, buffer, offset };
    for (command, status) in [
        (Command::DrawState(mixed), EINVAL),
        (Command::DrawState(mixed_off), EINVAL),
        (Command::DrawState(mixed_reversed), EINVAL),
        (Command::DrawState(reversed), EINVAL),
        (Command::DrawState(bad_enum), EINVAL),
        (Command::DrawState(no_width), EINVAL),
        (Command::DrawState(nan_offset), EINVAL),
        (Command::DrawState(infinite_offset), EINVAL),
        (Command::DrawState(bad_equation), EINVAL),
        (Command::TextureBind { unit: 32, target: tex::TEXTURE_2D, texture: 0 }, EINVAL),
        (Command::TextureBind { unit: 0, target: 0x0de0, texture: 0 }, EINVAL),
        (Command::TextureBind { unit: 0, target: tex::TEXTURE_CUBE_MAP, texture: 3 }, EINVAL),
        (Command::TextureBind { unit: 0, target: tex::TEXTURE_2D, texture: 9 }, ENOENT),
        (Command::Draw { mode: 7, first: 0, count: 3 }, EINVAL),
        (tri(1, draw::MAX_VERTICES), EINVAL),
        // GL_INT is no index type; UNSIGNED_INT (widened by the driver) is,
        // with its own alignment and size.
        (indexed(1, 0x1404, 2, 0), EINVAL),
        (indexed(1, draw::UNSIGNED_INT, 2, 2), EINVAL),
        (indexed(3, draw::UNSIGNED_INT, 2, 0), EINVAL),
        (indexed(1, draw::UNSIGNED_SHORT, 2, 1), EINVAL),
        // Review focus 5: indices past the store.
        (indexed(4, draw::UNSIGNED_SHORT, 2, 2), EINVAL),
        (indexed(draw::MAX_VERTICES, draw::UNSIGNED_BYTE, 2, 0), EINVAL),
        (indexed(1, draw::UNSIGNED_BYTE, 9, 0), ENOENT),
    ] {
        let mut exec = draw_ready();
        let before = exec.backend().calls.len();
        let s = encode(&[Command::BufferCreate { buffer: 8 }, command]);
        assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::ContextLost, 7, 2, status), "{command:?}");
        assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }], "{command:?}");
    }
    // Widened indices: two UNSIGNED_INT indices fill buffer 2's 8 bytes.
    let mut exec = draw_ready();
    let wide = Command::DrawIndexed { mode: draw::TRIANGLES, count: 2, type_: draw::UNSIGNED_INT, buffer: 2, offset: 0 };
    assert_eq!(run(&mut exec, 7, 2, &encode(&[wide])), completion(CompletionKind::Retired, 7, 2, 0));
    // A draw needs a target and a program in use.
    for setup in [Command::SurfaceBind { surface: 0 }, Command::ProgramUse { program: 0 }] {
        let mut exec = draw_ready();
        let s = encode(&[setup, tri(0, 3)]);
        assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::ContextLost, 7, 2, EINVAL), "{setup:?}");
    }
    // A draw the platform refuses is a guest driver defect.
    let mut exec = draw_ready();
    exec.backend_mut().draw_result = Err(EIO);
    assert_eq!(run(&mut exec, 7, 2, &encode(&[tri(0, 3)])), completion(CompletionKind::ContextLost, 7, 2, EPROTO));
}

// Retirement on GPU completion (protocol 2, slice 5 Task 1, ruling G3).

/// Create, bind and clear a 4x4 surface: GPU work with no readback.
fn setup_clear(context: u32) -> Vec<u8> {
    stream(context, |e| {
        e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(SURFACE).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
    })
}

/// Clear the bound surface.
fn clear_only(context: u32) -> Vec<u8> {
    stream(context, |e| e.clear(CLEAR_COLOR_BIT).unwrap())
}

/// Submit `s` and expect its answer to be deferred.
fn deferred(exec: &mut Executor<RecordingBackend>, context: u32, seqno: u64, s: &[u8]) {
    let dst = [ext(0x2000, 64)];
    let r = submit(context, seqno, s.len(), &[(KGPU_ACCESS_WRITE, &dst)]);
    assert_eq!(exec.handle_record(&r, s), None, "context {context} seqno {seqno}");
}

fn retired(context: u32, seqno: u64) -> Completion {
    completion(CompletionKind::Retired, context, seqno, 0)
}


#[test]
fn black_textures_of_each_sampler_kind() {
    // Version 24: an integer, unsigned integer or shadow sampler's black
    // texture reaches the backend as the kind the driver chose, on a unit
    // of any target; float black stays TextureBind's texture 0.
    use kgpu_stream::uni::SampleKind;
    let mut exec = draw_ready();
    let before = exec.backend().calls.len();
    let commands = [
        Command::TextureBindBlack { unit: 31, target: tex::TEXTURE_2D, kind: SampleKind::Int as u32 },
        Command::TextureBindBlack { unit: 1, target: tex::TEXTURE_CUBE_MAP, kind: SampleKind::Uint as u32 },
        Command::TextureBindBlack { unit: 2, target: tex::TEXTURE_2D, kind: SampleKind::Shadow as u32 },
        Command::TextureBindBlack { unit: 3, target: tex::TEXTURE_3D, kind: SampleKind::Int as u32 },
        Command::TextureBindBlack { unit: 4, target: tex::TEXTURE_2D_ARRAY, kind: SampleKind::Shadow as u32 },
    ];
    assert_eq!(run(&mut exec, 7, 2, &encode(&commands)), completion(CompletionKind::Retired, 7, 2, 0));
    assert_eq!(
        calls_after(&exec, before),
        [
            Call::TextureBindBlack { context: 7, unit: 31, target: tex::TEXTURE_2D, kind: 1 },
            Call::TextureBindBlack { context: 7, unit: 1, target: tex::TEXTURE_CUBE_MAP, kind: 2 },
            Call::TextureBindBlack { context: 7, unit: 2, target: tex::TEXTURE_2D, kind: 3 },
            Call::TextureBindBlack { context: 7, unit: 3, target: tex::TEXTURE_3D, kind: 1 },
            Call::TextureBindBlack { context: 7, unit: 4, target: tex::TEXTURE_2D_ARRAY, kind: 3 },
        ]
    );
    // A unit past the last, a target no unit binds, and the float kind or
    // no kind at all fault before anything runs.
    for command in [
        Command::TextureBindBlack { unit: 32, target: tex::TEXTURE_2D, kind: 1 },
        Command::TextureBindBlack { unit: 0, target: tex::CUBE_MAP_POSITIVE_X, kind: 1 },
        Command::TextureBindBlack { unit: 0, target: tex::TEXTURE_2D, kind: SampleKind::Float as u32 },
        Command::TextureBindBlack { unit: 0, target: tex::TEXTURE_2D, kind: 4 },
    ] {
        let mut exec = draw_ready();
        let before = exec.backend().calls.len();
        let s = encode(&[Command::BufferCreate { buffer: 8 }, command]);
        assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::ContextLost, 7, 2, EINVAL), "{command:?}");
        assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }], "{command:?}");
    }
}

#[test]
fn es3_sampler_uniforms_name_units_webgl_takes() {
    // OpenGL ES 3.0's sampler types upload a texture unit as sampler2D
    // does, below MAX_COMBINED_TEXTURE_IMAGE_UNITS, in a version 24 stream.
    use kgpu_stream::uni::{INLINE, INT_SAMPLER_2D, SAMPLER_2D_SHADOW, UNSIGNED_INT_SAMPLER_CUBE};
    let uniforms = [(0, "_ki", INT_SAMPLER_2D), (1, "_ku", UNSIGNED_INT_SAMPLER_CUBE), (2, "_ks", SAMPLER_2D_SHADOW)];
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &[], &uniforms);
    let commands = [
        create_program(5, 0, 3),
        uniform(5, 0, 1, INT_SAMPLER_2D, INLINE, &[3]),
        uniform(5, 1, 1, UNSIGNED_INT_SAMPLER_CUBE, INLINE, &[31]),
        uniform(5, 2, 1, SAMPLER_2D_SHADOW, INLINE, &[0]),
    ];
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::Retired, 7, 1, 0));
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory(&mut exec, &[], &uniforms);
    let commands = [create_program(5, 0, 3), uniform(5, 1, 1, UNSIGNED_INT_SAMPLER_CUBE, INLINE, &[32])];
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::ContextLost, 7, 1, EINVAL));
}

#[test]
fn submit_answers_no_completion_until_fence_signals() {
    let mut exec = recording();
    create(&mut exec, 1);
    exec.backend_mut().hold_fences(true);
    deferred(&mut exec, 1, 3, &setup_clear(1));
    exec.flush();
    assert_eq!(exec.poll(usize::MAX), []);
    assert_eq!(exec.pending(), 1);
    exec.backend_mut().hold_fences(false);
    assert_eq!(exec.poll(usize::MAX), [retired(1, 3)]);
    assert_eq!(exec.pending(), 0);
    let b = exec.backend();
    assert_eq!((b.fences_inserted, b.fences_deleted), (1, 1));
}

#[test]
fn one_fence_per_flush_batch() {
    let mut exec = recording();
    create(&mut exec, 1);
    deferred(&mut exec, 1, 1, &setup_clear(1));
    deferred(&mut exec, 1, 2, &clear_only(1));
    deferred(&mut exec, 1, 3, &clear_only(1));
    assert_eq!(exec.backend().fences_inserted, 0, "no fence before the flush");
    exec.flush();
    assert_eq!(exec.backend().fences_inserted, 1);
    // The batch's highest seqno for the context covers the rest.
    assert_eq!(exec.poll(usize::MAX), [retired(1, 3)]);
    // An empty batch makes no fence.
    exec.flush();
    assert_eq!(exec.backend().fences_inserted, 1);
}

#[test]
fn batches_retire_in_order_across_contexts() {
    let mut exec = recording();
    for context in [1, 2, 3] {
        create(&mut exec, context);
    }
    exec.backend_mut().hold_fences(true);
    // Batch A: context 2 runs first, then 1.
    deferred(&mut exec, 2, 1, &setup_clear(2));
    deferred(&mut exec, 1, 2, &setup_clear(1));
    deferred(&mut exec, 2, 3, &clear_only(2));
    exec.flush();
    // Batch B.
    deferred(&mut exec, 3, 4, &setup_clear(3));
    deferred(&mut exec, 1, 5, &clear_only(1));
    exec.flush();
    assert_eq!(exec.poll(usize::MAX), []);
    exec.backend_mut().hold_fences(false);
    // Bounded polls hand out the same order a piece at a time.
    let mut out = exec.poll(2);
    assert_eq!(out, [retired(2, 3), retired(1, 2)]);
    out = exec.poll(usize::MAX);
    assert_eq!(out, [retired(3, 4), retired(1, 5)]);
    assert_eq!(exec.backend().fences_deleted, 2);
}

#[test]
fn fault_after_run_suppresses_retired() {
    // In the same batch: the fault's ContextLost covers the earlier submit.
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    deferred(&mut exec, 1, 1, &setup_clear(1));
    deferred(&mut exec, 2, 2, &setup_clear(2));
    let bad = clear_and_read(8);
    let r = submit(1, 3, bad.len(), &[]);
    assert_eq!(
        exec.handle_record(&r, &bad),
        Some(completion(CompletionKind::ContextLost, 1, 3, EPROTO))
    );
    exec.flush();
    assert_eq!(exec.poll(usize::MAX), [retired(2, 2)], "only the bystander retires");
    // In an earlier, still pending batch.
    exec.backend_mut().hold_fences(true);
    deferred(&mut exec, 2, 4, &clear_only(2));
    exec.flush();
    let r = submit(2, 5, bad.len(), &[]);
    assert_eq!(
        exec.handle_record(&r, &bad).map(|c| c.kind),
        Some(CompletionKind::ContextLost)
    );
    exec.backend_mut().hold_fences(false);
    assert_eq!(exec.poll(usize::MAX), []);
    assert_eq!(exec.pending(), 0);
}

#[test]
fn destroy_with_pending_batch_still_retires() {
    let mut exec = recording();
    create(&mut exec, 1);
    exec.backend_mut().hold_fences(true);
    deferred(&mut exec, 1, 1, &setup_clear(1));
    exec.flush();
    assert_eq!(
        exec.handle_record(&control(SubmissionKind::ContextDestroy, 1), &[]),
        Some(retired(1, 0))
    );
    exec.backend_mut().hold_fences(false);
    // The kernel unpins the destroyed context's work only on this.
    assert_eq!(exec.poll(usize::MAX), [retired(1, 1)]);
}

#[test]
fn lost_renderer_faults_live_contexts_eio() {
    let mut exec = recording();
    for context in [1, 2, 3] {
        create(&mut exec, context);
    }
    exec.backend_mut().hold_fences(true);
    deferred(&mut exec, 1, 1, &setup_clear(1));
    deferred(&mut exec, 3, 2, &setup_clear(3));
    exec.flush();
    // Context 3 is destroyed with its work pending; its pins are released
    // by the loss too.
    exec.handle_record(&control(SubmissionKind::ContextDestroy, 3), &[]);
    exec.backend_mut().lost = true;
    let lost = |context| completion(CompletionKind::ContextLost, context, 0, EIO);
    assert_eq!(exec.poll(usize::MAX), [lost(1), lost(2), lost(3)]);
    assert_eq!(exec.pending(), 0);
    let r = submit(1, 4, clear_only(1).len(), &[]);
    assert_eq!(
        exec.handle_record(&r, &clear_only(1)),
        Some(completion(CompletionKind::ContextLost, 1, 4, EIO))
    );
    // A failed fence insertion means the same.
    let mut exec = recording();
    create(&mut exec, 1);
    deferred(&mut exec, 1, 1, &setup_clear(1));
    exec.backend_mut().fence_insert_result = Some(EIO);
    exec.flush();
    assert_eq!(exec.poll(usize::MAX), [lost(1)]);
}

#[test]
fn control_records_answer_immediately() {
    let mut exec = recording();
    exec.backend_mut().hold_fences(true);
    assert_eq!(
        exec.handle_record(&control(SubmissionKind::ContextCreate, 1), &[]),
        Some(completion(CompletionKind::ContextReady, 1, 0, 0))
    );
    assert_eq!(
        exec.handle_record(&control(SubmissionKind::ContextDestroy, 1), &[]),
        Some(retired(1, 0))
    );
    exec.flush();
    assert_eq!(exec.backend().fences_inserted, 0);
    assert_eq!(exec.pending(), 0);
}

#[test]
fn readback_batch_retires_without_fence() {
    let mut exec = recording();
    create(&mut exec, 1);
    exec.backend_mut().hold_fences(true);
    deferred(&mut exec, 1, 1, &clear_and_read(1));
    exec.flush();
    assert_eq!(exec.backend().fences_inserted, 0);
    // Held fences do not matter: the read has returned.
    assert_eq!(exec.poll(usize::MAX), [retired(1, 1)]);
    // A buffer read ending the batch counts the same.
    let commands = [
        Command::BufferCreate { buffer: 1 },
        Command::BufferData { buffer: 1, size: 8, usage: buf::STATIC_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 },
        Command::BufferRead { buffer: 1, offset: 0, size: 8, dst: 0 },
    ];
    let fill = stream(1, |e| commands.iter().for_each(|c| e.command(c).unwrap()));
    deferred(&mut exec, 1, 2, &fill);
    exec.flush();
    assert_eq!(exec.backend().fences_inserted, 0);
    assert_eq!(exec.poll(usize::MAX), [retired(1, 2)]);
}

#[test]
fn readback_batch_retires_earlier_pending_batches_first() {
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    exec.backend_mut().hold_fences(true);
    deferred(&mut exec, 1, 1, &setup_clear(1));
    exec.flush();
    // A synchronous read waits for every earlier command of the one
    // renderer, so the older batch is complete too, and retires first.
    deferred(&mut exec, 2, 2, &clear_and_read(2));
    exec.flush();
    assert_eq!(exec.poll(usize::MAX), [retired(1, 1), retired(2, 2)]);
    assert_eq!(exec.backend().fences_deleted, 1);
}

#[test]
fn instancing_records_follow_webgl_2() {
    use kgpu_stream::{AttribIPointer, draw};
    // OpenGL ES 3.0's integer arrays and current values, divisors and
    // instanced draws reach the backend as sent.
    let mut exec = draw_ready();
    let before = exec.backend().calls.len();
    let ipointer = AttribIPointer { index: 1, buffer: 2, size: 2, type_: vtx::INT, stride: 8, offset: 0 };
    let commands = [
        Command::AttribIPointer(ipointer),
        Command::AttribDivisor { index: 1, divisor: 3 },
        Command::AttribCurrentI { index: 2, unsigned: true, value: [u32::MAX, 1, 2, 3] },
        Command::AttribCurrentI { index: 3, unsigned: false, value: [(-5i32) as u32, 0, 0, 1] },
        Command::DrawInstanced { mode: draw::TRIANGLES, first: 0, count: 3, instances: 10 },
        Command::DrawIndexedInstanced {
            mode: draw::TRIANGLES,
            count: 3,
            type_: draw::UNSIGNED_SHORT,
            buffer: 2,
            offset: 2,
            instances: draw::MAX_INSTANCES,
        },
    ];
    assert_eq!(run(&mut exec, 7, 2, &encode(&commands)), completion(CompletionKind::Retired, 7, 2, 0));
    assert_eq!(
        calls_after(&exec, before),
        [
            Call::AttribIPointer { context: 7, pointer: ipointer },
            Call::AttribDivisor { context: 7, index: 1, divisor: 3 },
            Call::AttribCurrentI { context: 7, index: 2, unsigned: true, value: [u32::MAX, 1, 2, 3] },
            Call::AttribCurrentI { context: 7, index: 3, unsigned: false, value: [(-5i32) as u32, 0, 0, 1] },
            Call::DrawInstanced { context: 7, mode: draw::TRIANGLES, first: 0, count: 3, instances: 10 },
            // An indexed draw reads the element twin (Ruling S15).
            Call::CreateBuffer { context: 7, buffer: 2, twin: Twin::Element },
            Call::SeedBuffer { context: 7, buffer: 2, from: Twin::Other, size: 8, usage: buf::STATIC_DRAW },
            Call::DrawIndexedInstanced {
                context: 7,
                mode: draw::TRIANGLES,
                count: 3,
                type_: draw::UNSIGNED_SHORT,
                buffer: 2,
                offset: 2,
                instances: draw::MAX_INSTANCES,
            },
        ]
    );

    // An integer array obeys AttribPointer's layout rules with the integer
    // types, and every record names an attribute below the limit.
    let base = AttribIPointer { index: 0, buffer: 1, size: 4, type_: vtx::UNSIGNED_INT, stride: 0, offset: 0 };
    let with = |p: AttribIPointer| encode(&[Command::BufferCreate { buffer: 1 }, Command::AttribIPointer(p)]);
    for (p, status) in [
        (AttribIPointer { index: vtx::MAX_ATTRIBS, ..base }, EINVAL),
        (AttribIPointer { size: 0, ..base }, EINVAL),
        (AttribIPointer { size: 5, ..base }, EINVAL),
        (AttribIPointer { type_: vtx::FLOAT, ..base }, EINVAL),
        (AttribIPointer { type_: vtx::FIXED, ..base }, EINVAL),
        (AttribIPointer { stride: 256, type_: vtx::BYTE, ..base }, EINVAL),
        (AttribIPointer { stride: -4, ..base }, EINVAL),
        (AttribIPointer { stride: 6, ..base }, EINVAL),
        (AttribIPointer { offset: 2, ..base }, EINVAL),
        (AttribIPointer { offset: 1, type_: vtx::UNSIGNED_SHORT, ..base }, EINVAL),
        (AttribIPointer { buffer: 2, ..base }, ENOENT),
    ] {
        assert_faults_before_running(&with(p), status);
    }
    let limit = vtx::MAX_ATTRIBS;
    let current = Command::AttribCurrentI { index: limit, unsigned: false, value: [0; 4] };
    assert_faults_before_running(&encode(&[current]), EINVAL);
    assert_faults_before_running(&encode(&[Command::AttribDivisor { index: limit, divisor: 1 }]), EINVAL);
    for p in [
        AttribIPointer { stride: 255, type_: vtx::UNSIGNED_BYTE, size: 1, ..base },
        AttribIPointer { index: limit - 1, offset: 4, stride: 252, type_: vtx::INT, ..base },
    ] {
        let mut exec = recording();
        create(&mut exec, 7);
        assert_eq!(run(&mut exec, 7, 1, &with(p)), completion(CompletionKind::Retired, 7, 1, 0), "{p:?}");
    }

    // An instanced draw obeys its uninstanced form's rules, and WebGL 2
    // takes the instance count as a GLsizei.
    let tri = |first, count, instances| Command::DrawInstanced { mode: draw::TRIANGLES, first, count, instances };
    let indexed_in = |buffer, count, type_, offset, instances| Command::DrawIndexedInstanced {
        mode: draw::TRIANGLES,
        count,
        type_,
        buffer,
        offset,
        instances,
    };
    let indexed = |count, type_, offset, instances| indexed_in(2, count, type_, offset, instances);
    for (command, status) in [
        (Command::DrawInstanced { mode: 7, first: 0, count: 3, instances: 1 }, EINVAL),
        (tri(1, draw::MAX_VERTICES, 1), EINVAL),
        (tri(0, 3, draw::MAX_INSTANCES + 1), EINVAL),
        (indexed(1, 0x1404, 0, 1), EINVAL),
        (indexed(1, draw::UNSIGNED_SHORT, 1, 1), EINVAL),
        (indexed(4, draw::UNSIGNED_SHORT, 2, 1), EINVAL),
        (indexed(1, draw::UNSIGNED_SHORT, 0, draw::MAX_INSTANCES + 1), EINVAL),
        (indexed_in(9, 1, draw::UNSIGNED_BYTE, 0, 1), ENOENT),
    ] {
        let mut exec = draw_ready();
        let before = exec.backend().calls.len();
        let s = encode(&[command]);
        assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::ContextLost, 7, 2, status), "{command:?}");
        assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }], "{command:?}");
    }
    // An instanced draw needs a target and a program in use too.
    for setup in [Command::SurfaceBind { surface: 0 }, Command::ProgramUse { program: 0 }] {
        let mut exec = draw_ready();
        let s = encode(&[setup, tri(0, 3, 2)]);
        assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::ContextLost, 7, 2, EINVAL), "{setup:?}");
    }

    // A version 23 stream cannot carry them: each is newer than it.
    for command in [
        Command::AttribIPointer(ipointer),
        Command::AttribCurrentI { index: 0, unsigned: false, value: [0; 4] },
        Command::AttribDivisor { index: 0, divisor: 1 },
        tri(0, 3, 1),
        indexed(1, draw::UNSIGNED_SHORT, 0, 1),
    ] {
        let mut old = encode(&[command]);
        old[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
        assert_faults_before_running(&old, EPROTO);
    }
}

/// Context 7 with surface 1 bound and program 5 in use, capturing two
/// varyings into separate buffers; buffer 2 holds 64 bytes of other data
/// and buffer 3 32 bytes of element data.
fn feedback_ready() -> Executor<RecordingBackend> {
    use kgpu_stream::prog::SEPARATE_ATTRIBS;
    let mut exec = recording();
    create(&mut exec, 7);
    let memory = program_memory_capturing(&mut exec, &[(0, "_kpos")], &[], &["gl_Position", "_kv"]);
    let data = |buffer, size, target| Command::BufferData {
        buffer,
        size,
        usage: buf::STATIC_DRAW,
        src: buf::NO_SOURCE,
        target,
        src_offset: 0,
    };
    let commands = [
        Command::SurfaceCreate { surface: 1, width: 4, height: 4, depth_bits: 0, stencil_bits: 0, format: 0 },
        Command::SurfaceBind { surface: 1 },
        capturing_program(5, 1, 0, 2, SEPARATE_ATTRIBS),
        Command::ProgramUse { program: 5 },
        Command::BufferCreate { buffer: 2 },
        data(2, 64, buf::ARRAY_BUFFER),
        Command::BufferCreate { buffer: 3 },
        data(3, 32, buf::ELEMENT_ARRAY_BUFFER),
    ];
    assert_eq!(run_program(&mut exec, 1, &commands, &memory), completion(CompletionKind::Retired, 7, 1, 0));
    exec
}

#[test]
fn feedback_draws_capture_within_the_record() {
    use kgpu_stream::{FeedbackDraw, FeedbackRange, draw};
    // Each capturing draw binds its ranges, draws with capture on, and
    // unbinds them again, so no WebGL 2 binding outlives the record; a
    // buffer with an element twin has it re-seeded from the captured data.
    let mut exec = feedback_ready();
    let before = exec.backend().calls.len();
    let mut ranges = [FeedbackRange::default(); draw::FEEDBACK_POINTS];
    ranges[0] = FeedbackRange { buffer: 2, offset: 16, size: 48 };
    ranges[1] = FeedbackRange { buffer: 3, offset: 0, size: 32 };
    let f = FeedbackDraw { mode: draw::TRIANGLES, first: 0, count: 3, instances: 2, discard: true, ranges };
    let commands = [Command::AttribDetach { index: 4 }, Command::FeedbackDraw(f)];
    assert_eq!(run(&mut exec, 7, 2, &encode(&commands)), completion(CompletionKind::Retired, 7, 2, 0));
    let calls = calls_after(&exec, before).to_vec();
    let at = calls.iter().position(|c| matches!(c, Call::FeedbackRange { .. })).unwrap();
    // Buffer 3 had only its element twin: the capture writes the other
    // twin, made and seeded first.
    assert_eq!(
        calls[..at],
        [
            Call::AttribDetach { context: 7, index: 4 },
            Call::CreateBuffer { context: 7, buffer: 3, twin: Twin::Other },
            Call::SeedBuffer { context: 7, buffer: 3, from: Twin::Element, size: 32, usage: buf::STATIC_DRAW },
        ]
    );
    assert_eq!(
        calls[at..],
        [
            Call::FeedbackRange { context: 7, index: 0, buffer: 2, offset: 16, size: 48 },
            Call::FeedbackRange { context: 7, index: 1, buffer: 3, offset: 0, size: 32 },
            Call::FeedbackDraw { context: 7, mode: draw::TRIANGLES, first: 0, count: 3, instances: 2, discard: true },
            Call::FeedbackRange { context: 7, index: 0, buffer: 0, offset: 0, size: 0 },
            Call::FeedbackRange { context: 7, index: 1, buffer: 0, offset: 0, size: 0 },
            Call::SeedBuffer { context: 7, buffer: 3, from: Twin::Other, size: 32, usage: buf::STATIC_DRAW },
        ]
    );

    // A refused capture still unbinds its ranges before the context faults.
    let mut exec = feedback_ready();
    exec.backend_mut().draw_result = Err(EIO);
    let before = exec.backend().calls.len();
    let mut one = [FeedbackRange::default(); draw::FEEDBACK_POINTS];
    one[0] = FeedbackRange { buffer: 2, offset: 0, size: 16 };
    one[1] = FeedbackRange { buffer: 3, offset: 16, size: 16 };
    let f = FeedbackDraw { mode: 0, first: 0, count: 1, instances: 1, discard: false, ranges: one };
    let s = encode(&[Command::FeedbackDraw(f)]);
    assert_eq!(run(&mut exec, 7, 2, &s).kind, CompletionKind::ContextLost);
    let calls = calls_after(&exec, before);
    let draw_at = calls.iter().position(|c| matches!(c, Call::FeedbackDraw { .. })).unwrap();
    assert_eq!(calls[draw_at + 1], Call::FeedbackRange { context: 7, index: 0, buffer: 0, offset: 0, size: 0 });
}

#[test]
fn feedback_records_fault_before_running() {
    use kgpu_stream::{FeedbackDraw, FeedbackRange, draw};
    // A capturing draw names a capture mode, ranges for exactly the
    // points the program in use captures into, each of distinct buffers,
    // word aligned and within the buffer's store.
    let range = |buffer, offset, size| FeedbackRange { buffer, offset, size };
    let with = |a: FeedbackRange, b: FeedbackRange, c: FeedbackRange| {
        let mut ranges = [FeedbackRange::default(); draw::FEEDBACK_POINTS];
        ranges[0] = a;
        ranges[1] = b;
        ranges[2] = c;
        ranges
    };
    let none = FeedbackRange::default();
    let good = FeedbackDraw {
        mode: draw::TRIANGLES,
        first: 0,
        count: 3,
        instances: 1,
        discard: false,
        ranges: with(range(2, 0, 64), range(3, 0, 32), none),
    };
    for (f, status) in [
        (FeedbackDraw { mode: 2, ..good }, EINVAL),
        (FeedbackDraw { mode: 5, ..good }, EINVAL),
        (FeedbackDraw { instances: 0, ..good }, EINVAL),
        (FeedbackDraw { instances: draw::MAX_INSTANCES + 1, ..good }, EINVAL),
        (FeedbackDraw { first: 1, count: draw::MAX_VERTICES, ..good }, EINVAL),
        (FeedbackDraw { ranges: with(none, none, none), ..good }, EINVAL),
        (FeedbackDraw { ranges: with(range(2, 0, 64), none, range(3, 0, 32)), ..good }, EINVAL),
        (FeedbackDraw { ranges: with(range(2, 0, 64), range(2, 0, 32), none), ..good }, EINVAL),
        (FeedbackDraw { ranges: with(range(2, 2, 60), range(3, 0, 32), none), ..good }, EINVAL),
        (FeedbackDraw { ranges: with(range(2, 0, 62), range(3, 0, 32), none), ..good }, EINVAL),
        (FeedbackDraw { ranges: with(range(2, 0, 0), range(3, 0, 32), none), ..good }, EINVAL),
        (FeedbackDraw { ranges: with(range(2, 4, 64), range(3, 0, 32), none), ..good }, EINVAL),
        (FeedbackDraw { ranges: with(range(2, 0, 64), range(9, 0, 32), none), ..good }, ENOENT),
        // The program captures into two points, not one or three.
        (FeedbackDraw { ranges: with(range(2, 0, 64), none, none), ..good }, EINVAL),
        (FeedbackDraw { ranges: with(range(2, 0, 32), range(3, 0, 32), range(2, 32, 32)), ..good }, EINVAL),
    ] {
        let mut exec = feedback_ready();
        let before = exec.backend().calls.len();
        let s = encode(&[Command::FeedbackDraw(f)]);
        assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::ContextLost, 7, 2, status), "{f:?}");
        assert_eq!(calls_after(&exec, before), [Call::DestroyContext { context: 7 }], "{f:?}");
    }
    // A program that captures nothing cannot be drawn with capture, and
    // an array index past the limit cannot be detached.
    let mut exec = draw_ready();
    let s = encode(&[Command::FeedbackDraw(FeedbackDraw { ranges: with(range(2, 0, 8), none, none), ..good })]);
    assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::ContextLost, 7, 2, EINVAL));
    assert_faults_before_running(&encode(&[Command::AttribDetach { index: vtx::MAX_ATTRIBS }]), EINVAL);

    // A version 23 stream cannot carry either record.
    for command in [Command::FeedbackDraw(good), Command::AttribDetach { index: 0 }] {
        let mut old = encode(&[command]);
        old[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
        assert_faults_before_running(&old, EPROTO);
    }
}

#[test]
fn buffer_copies_go_twin_to_twin() {
    // ES 3.0.6 §2.10.5's copies: each twin the destination has takes the
    // copy from the source's twin of its type, made and seeded first if
    // the source lacks it, since WebGL 2 copies no data between element
    // and other data.
    let (other, element) = (Twin::Other, Twin::Element);
    let mut exec = recording();
    create(&mut exec, 7);
    let indices = Command::BufferData { buffer: 2, size: 16, usage: buf::STATIC_DRAW, src: buf::NO_SOURCE, target: buf::ELEMENT_ARRAY_BUFFER, src_offset: 0 };
    let copy = |read, write, read_offset, write_offset, size| Command::BufferCopy { read, write, read_offset, write_offset, size };
    let s = encode(&[
        Command::BufferCreate { buffer: 1 },
        Command::BufferCreate { buffer: 2 },
        data(1, 16, buf::DYNAMIC_COPY, buf::NO_SOURCE),
        indices,
        copy(1, 2, 0, 4, 8),
    ]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(
        calls_after(&exec, 1)[4..],
        [
            Call::CreateBuffer { context: 7, buffer: 1, twin: element },
            Call::SeedBuffer { context: 7, buffer: 1, from: other, size: 16, usage: buf::DYNAMIC_COPY },
            Call::CopyBuffer { context: 7, twin: element, read: 1, write: 2, read_offset: 0, write_offset: 4, size: 8 },
        ]
    );
    // Buffer 1 now has both twins: a copy into it writes both, making
    // buffer 2's other-data twin first. A copy inside one buffer between
    // regions that only touch is fine, and an empty copy touches nothing.
    let before = exec.backend().calls.len();
    let s = encode(&[copy(2, 1, 12, 0, 4), copy(1, 1, 0, 8, 8), copy(1, 2, 16, 16, 0)]);
    assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::Retired, 7, 2, 0));
    let within = |twin| Call::CopyBuffer { context: 7, twin, read: 1, write: 1, read_offset: 0, write_offset: 8, size: 8 };
    assert_eq!(
        calls_after(&exec, before),
        [
            Call::CreateBuffer { context: 7, buffer: 2, twin: other },
            Call::SeedBuffer { context: 7, buffer: 2, from: element, size: 16, usage: buf::STATIC_DRAW },
            Call::CopyBuffer { context: 7, twin: other, read: 2, write: 1, read_offset: 12, write_offset: 0, size: 4 },
            Call::CopyBuffer { context: 7, twin: element, read: 2, write: 1, read_offset: 12, write_offset: 0, size: 4 },
            within(other),
            within(element),
        ]
    );

    // Each region lies inside its store, and regions of one buffer do not
    // overlap; both buffers are live.
    let setup = [Command::BufferCreate { buffer: 1 }, Command::BufferCreate { buffer: 2 }, data(1, 16, buf::STATIC_DRAW, buf::NO_SOURCE), data(2, 8, buf::STATIC_DRAW, buf::NO_SOURCE)];
    for (command, status) in [
        (copy(1, 2, 0, 1, 8), EINVAL),
        (copy(2, 1, 1, 0, 8), EINVAL),
        (copy(1, 2, u32::MAX, 0, 1), EINVAL),
        (copy(1, 1, 0, 7, 8), EINVAL),
        (copy(1, 1, 8, 1, 8), EINVAL),
        (copy(1, 3, 0, 0, 1), ENOENT),
        (copy(3, 1, 0, 0, 0), ENOENT),
    ] {
        let mut commands = setup.to_vec();
        commands.push(command);
        assert_faults_before_running(&encode(&commands), status);
    }
}

#[test]
fn read_usages_reach_webgl_as_drawing_usages() {
    // A READ usage reaches either twin as the drawing usage of the same
    // frequency (seeding a new twin is `pack_reads_land_in_the_other_twin`);
    // other usages pass unchanged.
    // [RUNTIME-WORKAROUND: CHROMIUM-READ-USAGE-SHADOW-COPY] The mapping
    // this pins exists only for that defect.
    let (other, element) = (Twin::Other, Twin::Element);
    let mut exec = recording();
    create(&mut exec, 7);
    let before = exec.backend().calls.len();
    let data = |buffer, usage, target| Command::BufferData { buffer, size: 16, usage, src: buf::NO_SOURCE, target, src_offset: 0 };
    let s = encode(&[
        Command::BufferCreate { buffer: 4 },
        data(4, buf::STATIC_READ, buf::ELEMENT_ARRAY_BUFFER),
        data(4, buf::DYNAMIC_READ, buf::ARRAY_BUFFER),
        Command::BufferCreate { buffer: 5 },
        data(5, buf::STREAM_READ, buf::ARRAY_BUFFER),
        data(5, buf::STREAM_COPY, buf::ARRAY_BUFFER),
    ]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let stores: Vec<_> = calls_after(&exec, before).iter().filter(|c| matches!(c, Call::BufferData { .. })).cloned().collect();
    let call = |buffer, twin, usage| Call::BufferData { context: 7, buffer, twin, size: 16, usage, src: None };
    assert_eq!(
        stores,
        [
            call(4, element, buf::STATIC_DRAW),
            call(4, element, buf::DYNAMIC_DRAW),
            call(5, other, buf::STREAM_DRAW),
            call(5, other, buf::STREAM_COPY),
        ]
    );
}

#[test]
fn pack_reads_land_in_the_other_twin() {
    // A read into a pixel pack buffer: WebGL 2 binds only other data
    // there, so the read makes that twin, and an element twin is seeded
    // from it again afterwards.
    let (other, element) = (Twin::Other, Twin::Element);
    let read = |x, y, w, h, offset, stride, flip| {
        Command::ReadPixelsToBuffer(kgpu_stream::ReadPixelsToBuffer {
            x, y, w, h, type_: tex::UNSIGNED_BYTE, buffer: 4, offset, stride, flip,
        })
    };
    let setup = [
        Command::SurfaceCreate { surface: 1, width: 4, height: 4, depth_bits: 0, stencil_bits: 0, format: 0 },
        Command::SurfaceBind { surface: 1 },
        Command::BufferCreate { buffer: 4 },
        Command::BufferData { buffer: 4, size: 64, usage: buf::STREAM_READ, src: buf::NO_SOURCE, target: buf::ELEMENT_ARRAY_BUFFER, src_offset: 0 },
    ];
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run(&mut exec, 7, 1, &encode(&setup)), completion(CompletionKind::Retired, 7, 1, 0));
    let before = exec.backend().calls.len();
    // Tight rows bottom up are one platform read; padded or flipped rows
    // are read one at a time, each to its place.
    let s = encode(&[read(1, 1, 2, 2, 8, 8, false), read(0, 2, 1, 2, 1, 12, true), read(0, 0, 0, 3, 0, 0, false)]);
    assert_eq!(run(&mut exec, 7, 2, &s), completion(CompletionKind::Retired, 7, 2, 0));
    let to = |x, y, w, h, offset| Call::ReadPixelsToBuffer { context: 7, x, y, w, h, type_: tex::UNSIGNED_BYTE, buffer: 4, offset };
    // Each twin is seeded with the drawing usage of the store's frequency
    // (`webgl_usage`).
    let seed = Call::SeedBuffer { context: 7, buffer: 4, from: other, size: 64, usage: buf::STREAM_DRAW };
    assert_eq!(
        calls_after(&exec, before),
        [
            Call::CreateBuffer { context: 7, buffer: 4, twin: other },
            Call::SeedBuffer { context: 7, buffer: 4, from: element, size: 64, usage: buf::STREAM_DRAW },
            to(1, 1, 2, 2, 8),
            seed.clone(),
            to(0, 2, 1, 1, 13),
            to(0, 3, 1, 1, 1),
            seed,
        ]
    );
    // A read is not a readback: the guest waits for nothing it returns.

    // A float read's offset and stride are multiples of 4; every row lies
    // inside the store; the type is one ReadPixels reads; a target is bound.
    let float = |offset, stride| {
        Command::ReadPixelsToBuffer(kgpu_stream::ReadPixelsToBuffer {
            x: 0, y: 0, w: 1, h: 2, type_: tex::FLOAT, buffer: 4, offset, stride, flip: false,
        })
    };
    let half = Command::ReadPixelsToBuffer(kgpu_stream::ReadPixelsToBuffer {
        x: 0, y: 0, w: 1, h: 1, type_: tex::HALF_FLOAT, buffer: 4, offset: 0, stride: 8, flip: false,
    });
    for (command, status) in [
        (float(2, 16), EINVAL),
        (float(0, 18), EINVAL),
        (float(36, 16), EINVAL),
        (float(32, 16), 0),
        (float(0, 16), 0),
        (read(0, 0, 2, 2, 0, 4, false), EINVAL),
        (read(0, 0, 4, 4, 1, 16, false), EINVAL),
        (read(0, 0, -1, 1, 0, 0, false), EINVAL),
        (read(0, 0, 1, -1, 0, 4, false), EINVAL),
        (half, EINVAL),
    ] {
        let mut commands = setup.to_vec();
        commands.push(command);
        let mut exec = recording();
        create(&mut exec, 7);
        let want = if status == 0 { CompletionKind::Retired } else { CompletionKind::ContextLost };
        assert_eq!(run(&mut exec, 7, 1, &encode(&commands)), completion(want, 7, 1, status), "{command:?}");
    }
    let mut unbound = setup.to_vec();
    unbound[1] = Command::SurfaceBind { surface: 0 };
    unbound.push(read(0, 0, 1, 1, 0, 4, false));
    assert_faults_before_running(&encode(&unbound), EINVAL);
    let mut unknown = setup[..2].to_vec();
    unknown.push(read(0, 0, 1, 1, 0, 4, false));
    assert_faults_before_running(&encode(&unknown), ENOENT);

    // A version 23 stream can carry neither record, nor an ES 3.0 usage.
    let es3_usage = [Command::BufferCreate { buffer: 1 }, data(1, 4, buf::STATIC_COPY, buf::NO_SOURCE)];
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run(&mut exec, 7, 1, &encode(&es3_usage)), completion(CompletionKind::Retired, 7, 1, 0));
    let copy = Command::BufferCopy { read: 1, write: 1, read_offset: 0, write_offset: 0, size: 0 };
    for commands in [&es3_usage[..], &[copy][..], &[read(0, 0, 0, 0, 0, 0, false)][..]] {
        let mut old = encode(commands);
        old[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
        let status = if commands.len() == 2 { EINVAL } else { EPROTO };
        assert_faults_before_running(&old, status);
    }
}

#[test]
fn draw_after_readback_still_fences() {
    let mut exec = recording();
    create(&mut exec, 1);
    let s = stream(1, |e| {
        e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(SURFACE).unwrap();
        e.read_pixels(0, 0, 4, 4, 0x1401, 0).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
    });
    deferred(&mut exec, 1, 1, &s);
    exec.flush();
    assert_eq!(exec.backend().fences_inserted, 1);
    // A read in an earlier submit does not cover a later one's work.
    deferred(&mut exec, 1, 2, &clear_again(1));
    deferred(&mut exec, 1, 3, &clear_only(1));
    exec.flush();
    assert_eq!(exec.backend().fences_inserted, 2);
}

#[test]
fn malformed_display_record_faults_device() {
    // Every protocol 2 kind is implemented once Task 8a lands: a display
    // record naming a context, or with a payload that is no DisplayOp, is
    // one the kernel could not have sent, so it faults the device (never
    // the context) and answers nothing.
    let mut exec = recording();
    create(&mut exec, 7);
    let mut out = vec![0u8; 64];
    let payload: &[u8] = &[0; 16];
    let n = encode_submission(&mut out, &SubmissionHeader { kind: SubmissionKind::Display, context: 7, seqno: 1 },
        &[], &[], payload).unwrap();
    assert_eq!(exec.handle_record(&out[..n], &[]), None);
    assert!(exec.device_faulted());
}

// Review of Task 1, minor 2: the "ends in a read" rule follows the last
// backend work of the batch, wherever it is issued. A destroy, a create,
// or a fault that deletes a context's objects after the read is GL work
// the read did not wait for, so the batch is fenced.
#[test]
fn backend_work_after_readback_fences_the_batch() {
    for after in ["destroy", "create", "fault"] {
        let mut exec = recording();
        create(&mut exec, 1);
        create(&mut exec, 2);
        exec.backend_mut().hold_fences(true);
        deferred(&mut exec, 1, 1, &clear_and_read(1));
        match after {
            "destroy" => {
                exec.handle_record(&control(SubmissionKind::ContextDestroy, 2), &[]);
            }
            "create" => {
                exec.handle_record(&control(SubmissionKind::ContextCreate, 3), &[]);
            }
            _ => {
                // A stream shorter than the record's extents: refused
                // before it runs, and the fault deletes context 2.
                let s = clear_only(2);
                let r = submit(2, 2, s.len() + 4, &[]);
                assert_eq!(exec.handle_record(&r, &s).map(|c| c.kind), Some(CompletionKind::ContextLost));
            }
        }
        exec.flush();
        assert_eq!(exec.backend().fences_inserted, 1, "{after}");
        assert_eq!(exec.poll(usize::MAX), [], "{after}: the fence is held");
        exec.backend_mut().hold_fences(false);
        assert_eq!(exec.poll(usize::MAX), [retired(1, 1)], "{after}");
    }
}

// Review of Task 1, minor 8: a submit that faults before running, on a
// context with no backend state, issues nothing, so the read still ends
// the batch; and the read's own retirement survives the other context's
// fault.
#[test]
fn readback_then_submit_faulting_before_running_retires_at_once() {
    let mut exec = recording();
    create(&mut exec, 1);
    exec.backend_mut().hold_fences(true);
    deferred(&mut exec, 1, 1, &clear_and_read(1));
    let s = clear_only(9);
    let r = submit(9, 2, s.len(), &[]);
    assert_eq!(exec.handle_record(&r, &s).map(|c| c.kind), Some(CompletionKind::ContextLost));
    exec.flush();
    assert_eq!(exec.backend().fences_inserted, 0);
    assert_eq!(exec.poll(usize::MAX), [retired(1, 1)]);
}

// Review of Task 1, minor 8: a destroyed context's Retired that has
// signaled but not been polled is not taken back by a later lost
// renderer; only work still unanswered is.
#[test]
fn signaled_retired_of_destroyed_context_survives_lose_all() {
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    deferred(&mut exec, 2, 1, &setup_clear(2));
    exec.flush();
    exec.handle_record(&control(SubmissionKind::ContextDestroy, 2), &[]);
    // Moves the signaled batch to the decided answers without taking any.
    assert_eq!(exec.poll(0), []);
    deferred(&mut exec, 1, 2, &setup_clear(1));
    exec.backend_mut().fence_insert_result = Some(EIO);
    exec.flush();
    assert_eq!(
        exec.poll(usize::MAX),
        [retired(2, 1), completion(CompletionKind::ContextLost, 1, 0, EIO)]
    );
}

// Ruling G5: the GPU worker never writes guest memory. A read names the
// table entry it fills and the bytes it writes there, so the shell posts
// exactly those bytes and the kernel worker writes them at that entry's
// extents; the backend never sees an extent.
#[test]
fn reads_name_their_entry_and_length_not_its_extents() {
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[
        Command::SurfaceCreate { surface: 1, width: 4, height: 4, depth_bits: 0, stencil_bits: 0, format: 0 },
        Command::SurfaceBind { surface: 1 },
        Command::ReadPixels { type_: tex::UNSIGNED_BYTE, x: 0, y: 0, w: 2, h: 2, buffer: 1 },
        Command::BufferCreate { buffer: 4 },
        data(4, 12, buf::STATIC_DRAW, 0),
        Command::BufferRead { buffer: 4, offset: 2, size: 6, dst: 2 },
    ]);
    let (src, big, split) = ([ext(0x3000, 64)], [ext(0x8000, 100)], [ext(0x9000, 2), ext(0xa000, 30)]);
    let tables: &[(u32, &[Extent])] = &[(KGPU_ACCESS_READ, &src), (KGPU_ACCESS_WRITE, &big), (KGPU_ACCESS_WRITE, &split)];
    assert_eq!(run_with(&mut exec, 5, &s, tables), completion(CompletionKind::Retired, 7, 5, 0));
    let reads: Vec<&Call> =
        exec.backend().calls.iter().filter(|c| matches!(c, Call::ReadPixels { type_: tex::UNSIGNED_BYTE, .. } | Call::ReadBuffer { .. })).collect();
    assert_eq!(
        reads,
        [
            &Call::ReadPixels { type_: tex::UNSIGNED_BYTE, context: 7, x: 0, y: 0, w: 2, h: 2, dst: target(5, 1, 16) },
            &Call::ReadBuffer { context: 7, buffer: 4, twin: Twin::Other, offset: 2, dst: target(5, 2, 6) },
        ]
    );
}

// One error drain per context run (slice 5 ruling G4, F14; review C1, I1).
// The recording backend scripts GL refusals as pending error flags
// (`raise_on`), which only `check` drains, as WebGL's `getError` does.

const GL_INVALID_OPERATION: u32 = 0x0502;
const ENOMEM: i32 = -12;

/// A first stream that creates and binds a surface and clears it, with
/// no read (a read is checked at once): commands 0..3.
fn first_clear(context: u32) -> Vec<u8> {
    stream(context, |e| {
        e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(SURFACE).unwrap();
        e.viewport(0, 0, 4, 4).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
    })
}

fn refuse_clears_of_1(call: &Call) -> Option<u32> {
    matches!(call, Call::Clear { context: 1, .. }).then_some(GL_INVALID_OPERATION)
}

/// Hand one record over as `ge_handle` does: the answers its owner change
/// decided, then its own.
fn handle(exec: &mut Executor<RecordingBackend>, record: &[u8], s: &[u8]) -> Vec<Completion> {
    let own = exec.handle_record(record, s);
    let mut out = exec.take_immediate();
    out.extend(own);
    out
}

fn with_write(context: u32, seqno: u64, s: &[u8]) -> Vec<u8> {
    submit(context, seqno, s.len(), &[(KGPU_ACCESS_WRITE, &[ext(0x2000, 64)])])
}

/// Every answer the flush and poll that end a pump give.
fn end_pump(exec: &mut Executor<RecordingBackend>) -> Vec<Completion> {
    exec.flush();
    exec.poll(usize::MAX)
}

#[test]
fn drain_errors_maps_and_bounds_the_flags() {
    use crate::backend::{GL_OUT_OF_MEMORY, MAX_ERROR_FLAGS, drain_errors};
    let drain = |flags: &[u32], lost: bool| {
        let mut reads = 0;
        let status = drain_errors(|| { reads += 1; flags.get(reads - 1).copied().unwrap_or(0) }, || lost);
        (status, reads)
    };
    assert_eq!(drain(&[], false), (0, 1));
    assert_eq!(drain(&[GL_INVALID_OPERATION, GL_OUT_OF_MEMORY], false), (ENOMEM, 3));
    assert_eq!(drain(&[GL_INVALID_OPERATION; 2], false), (EPROTO, 3));
    assert_eq!(drain(&[GL_OUT_OF_MEMORY; MAX_ERROR_FLAGS], false), (ENOMEM, MAX_ERROR_FLAGS + 1));
    // A 17th flag is a fault in itself, whatever the first 16 were: of
    // the renderer, not of a context (Task 3 review M4).
    assert_eq!(drain(&[GL_OUT_OF_MEMORY; MAX_ERROR_FLAGS + 4], false),
        (crate::backend::CHECK_TOO_MANY_FLAGS, MAX_ERROR_FLAGS + 1));
    assert_eq!(drain(&[], true), (EIO, 1));
}

#[test]
fn refusal_reported_to_its_context_only() {
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    exec.backend_mut().raise_on = Some(refuse_clears_of_1);
    let a = first_clear(1);
    // Context 1's clear is refused, but nothing asks yet: its run is open.
    assert_eq!(handle(&mut exec, &submit(1, 10, a.len(), &[]), &a), vec![]);
    let releases = exec.backend().releases.len();
    // Context 2's record ends context 1's run with its check, which
    // faults context 1 alone, before context 2's work runs.
    let b = clear_and_read(2);
    assert_eq!(handle(&mut exec, &with_write(2, 11, &b), &b),
        vec![completion(CompletionKind::ContextLost, 1, 10, EPROTO)]);
    assert_eq!(exec.backend().diags,
        vec!["kgpu: context 1 refused a call in seqno 10..10, commands 0..3: EPROTO".to_string()]);
    // The switch released every cached binding (review C1).
    assert!(exec.backend().releases.len() > releases);
    assert_eq!(end_pump(&mut exec), vec![completion(CompletionKind::Retired, 2, 11, 0)]);
    let c = clear_again(2);
    assert_eq!(handle(&mut exec, &with_write(2, 12, &c), &c), vec![]);
    assert_eq!(end_pump(&mut exec), vec![completion(CompletionKind::Retired, 2, 12, 0)]);
    // Context 1's run was dropped, context 2's posted.
    let checked: Vec<bool> = exec.backend().checked.iter().map(|&(_, ok)| ok).collect();
    assert_eq!(&checked[checked.len() - 3..], &[false, true, true]);
    assert_eq!(exec.backend().diags.len(), 1);
}

#[test]
fn multiple_error_flags_drained() {
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    exec.backend_mut().raise_on = Some(|call| match call {
        Call::Clear { context: 1, .. } | Call::Viewport { context: 1, .. } => Some(GL_INVALID_OPERATION),
        _ => None,
    });
    let a = first_clear(1);
    handle(&mut exec, &submit(1, 10, a.len(), &[]), &a);
    assert_eq!(exec.backend().flags.len(), 2);
    let b = clear_and_read(2);
    assert_eq!(handle(&mut exec, &with_write(2, 11, &b), &b),
        vec![completion(CompletionKind::ContextLost, 1, 10, EPROTO)]);
    // The run's one check drained both flags: none is left for context 2,
    // whose run retires.
    assert!(exec.backend().flags.is_empty());
    assert_eq!(end_pump(&mut exec), vec![completion(CompletionKind::Retired, 2, 11, 0)]);
}

#[test]
fn out_of_memory_maps_to_enomem() {
    let mut exec = recording();
    create(&mut exec, 1);
    exec.backend_mut().raise_on = Some(|call| matches!(call, Call::Clear { .. }).then_some(0x0505));
    let a = first_clear(1);
    assert_eq!(handle(&mut exec, &submit(1, 10, a.len(), &[]), &a), vec![]);
    assert_eq!(end_pump(&mut exec), vec![completion(CompletionKind::ContextLost, 1, 10, ENOMEM)]);
    assert!(!exec.device_faulted());
}

#[test]
fn same_context_runs_share_one_check() {
    let mut exec = recording();
    create(&mut exec, 1);
    let (checks, checked, releases) =
        (exec.backend().checks.len(), exec.backend().checked.len(), exec.backend().releases.len());
    let first = first_clear(1);
    assert_eq!(handle(&mut exec, &submit(1, 10, first.len(), &[]), &first), vec![]);
    for seqno in 11..15 {
        let s = stream(1, |e| e.clear(CLEAR_COLOR_BIT).unwrap());
        assert_eq!(handle(&mut exec, &submit(1, seqno, s.len(), &[]), &s), vec![]);
    }
    assert_eq!(exec.backend().checks.len(), checks, "no check inside the run");
    assert_eq!(end_pump(&mut exec), vec![completion(CompletionKind::Retired, 1, 14, 0)]);
    // Three checks in all: one for the five submits' run, and one for
    // each device run, the flush's fence and the poll that found it
    // signaled. Only the context run posts readbacks and releases.
    assert_eq!(exec.backend().checked.len() - checked, 1);
    assert_eq!(exec.backend().releases.len() - releases, 1);
    assert_eq!(exec.backend().checks.len() - checks, 3);
}

#[test]
fn presenter_runs_after_check() {
    // The presenter (slice 5 Task 8b) runs as device work; `device_work`
    // stands in for it until then.
    let mut exec = recording();
    create(&mut exec, 1);
    let a = first_clear(1);
    handle(&mut exec, &submit(1, 10, a.len(), &[]), &a);
    let at = exec.backend().calls.len();
    let marker = Call::Viewport { context: 0, x: 0, y: 0, w: 1, h: 1 };
    exec.device_work(|b| b.calls.push(marker.clone()));
    let b = exec.backend();
    assert_eq!(b.calls[at], marker);
    // Context 1's run was checked, released and posted before the
    // presenter's first call, and the device run was checked after it.
    assert!(b.checks.contains(&at));
    assert!(b.releases.contains(&at));
    assert_eq!(b.checked.last(), Some(&(at, true)));
    assert_eq!(b.checks.last(), Some(&(at + 1)));
    assert_eq!(end_pump(&mut exec), vec![completion(CompletionKind::Retired, 1, 10, 0)]);
}

#[test]
fn check_each_call_same_outcome() {
    let scenario = |each: bool| {
        let mut exec = recording();
        create(&mut exec, 1);
        create(&mut exec, 2);
        exec.backend_mut().raise_on = Some(refuse_clears_of_1);
        exec.backend_mut().check_each_call = each;
        let a = stream(1, |e| {
            e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
            e.surface_bind(SURFACE).unwrap();
            e.viewport(0, 0, 4, 4).unwrap();
            e.clear(CLEAR_COLOR_BIT).unwrap();
            e.viewport(0, 0, 2, 2).unwrap();
            e.clear_color(1.0, 0.0, 0.0, 1.0).unwrap();
        });
        let mut done = handle(&mut exec, &submit(1, 10, a.len(), &[]), &a);
        let b = clear_and_read(2);
        done.extend(handle(&mut exec, &with_write(2, 11, &b), &b));
        done.extend(end_pump(&mut exec));
        (done, exec.backend().diags.clone())
    };
    let (deferred, deferred_diag) = scenario(false);
    let (each, each_diag) = scenario(true);
    let expected = vec![completion(CompletionKind::ContextLost, 1, 10, EPROTO), completion(CompletionKind::Retired, 2, 11, 0)];
    assert_eq!(deferred, expected);
    assert_eq!(each, expected);
    // Only the range narrows: to the refused clear, command 3.
    assert_eq!(deferred_diag, vec!["kgpu: context 1 refused a call in seqno 10..10, commands 0..5: EPROTO".to_string()]);
    assert_eq!(each_diag, vec!["kgpu: context 1 refused a call in seqno 10..10, commands 0..3: EPROTO".to_string()]);
}

#[test]
fn device_run_failure_faults_device() {
    // An error left by fence insertion is the device's, never a context's.
    let mut exec = recording();
    create(&mut exec, 1);
    let a = first_clear(1);
    handle(&mut exec, &submit(1, 10, a.len(), &[]), &a);
    exec.backend_mut().fence_flag = Some(GL_INVALID_OPERATION);
    exec.flush();
    assert!(exec.device_faulted());
    assert_eq!(exec.poll(usize::MAX), vec![]);
    assert_eq!(exec.backend().diags, vec!["kgpu: device work refused a call: EPROTO".to_string()]);
    // Context 1's own run passed its check before the fence was made.
    assert_eq!(exec.backend().checked.last().map(|&(_, ok)| ok), Some(true));

    // And one left by a fence's status query, in a poll.
    let mut exec = recording();
    create(&mut exec, 1);
    handle(&mut exec, &submit(1, 10, a.len(), &[]), &a);
    exec.backend_mut().hold_fences(true);
    exec.flush();
    assert!(!exec.device_faulted());
    exec.backend_mut().fence_flag = Some(GL_INVALID_OPERATION);
    assert_eq!(exec.poll(usize::MAX), vec![]);
    assert!(exec.device_faulted());
    // Every entry point stops: no record is handled after the fault.
    let calls = exec.backend().calls.len();
    let s = stream(1, |e| e.clear(CLEAR_COLOR_BIT).unwrap());
    assert_eq!(handle(&mut exec, &submit(1, 11, s.len(), &[]), &s), vec![]);
    assert_eq!(exec.backend().calls.len(), calls);
}

#[test]
fn readbacks_dropped_on_failed_check() {
    let mut exec = recording();
    create(&mut exec, 1);
    exec.backend_mut().raise_on = Some(refuse_clears_of_1);
    let checked = exec.backend().checked.len();
    let a = stream(1, |e| {
        e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(SURFACE).unwrap();
        e.viewport(0, 0, 4, 4).unwrap();
        e.read_pixels(0, 0, 4, 4, 0x1401, 0).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
    });
    assert_eq!(handle(&mut exec, &with_write(1, 10, &a), &a), vec![]);
    assert!(exec.backend().calls.iter().any(|c| matches!(c, Call::ReadPixels { type_: tex::UNSIGNED_BYTE, context: 1, .. })));
    // The read's own check passed, but the readback waits for the run's:
    // nothing is posted until the run ends, and then it is dropped.
    assert_eq!(exec.backend().checked.len(), checked);
    assert_eq!(end_pump(&mut exec), vec![completion(CompletionKind::ContextLost, 1, 10, EPROTO)]);
    assert_eq!(exec.backend().checked[checked..].iter().map(|&(_, ok)| ok).collect::<Vec<_>>(), vec![false]);
}

#[test]
fn a_refused_read_faults_before_it_is_used() {
    // A read is checked at once (ruling G4: the executor branches on it).
    let mut exec = recording();
    create(&mut exec, 1);
    exec.backend_mut().raise_on = Some(|call| matches!(call, Call::ReadPixels { type_: tex::UNSIGNED_BYTE, .. }).then_some(GL_INVALID_OPERATION));
    let a = clear_and_read(1);
    assert_eq!(handle(&mut exec, &with_write(1, 10, &a), &a),
        vec![completion(CompletionKind::ContextLost, 1, 10, EPROTO)]);
    assert_eq!(exec.backend().diags, vec!["kgpu: context 1 refused a call in seqno 10..10, commands 0..5: EPROTO".to_string()]);
    assert_eq!(exec.backend().checked.last().map(|&(_, ok)| ok), Some(false));
}

#[test]
fn a_seventeenth_flag_faults_the_device_not_the_context() {
    // Task 3 review M4: a renderer still answering errors after 16 reads
    // is broken. The run's context is not charged (its loss reaches the
    // guest as the device reset's), and nothing of the run is posted.
    let mut exec = recording();
    create(&mut exec, 1);
    let a = clear_and_read(1);
    assert_eq!(handle(&mut exec, &with_write(1, 10, &a), &a), vec![]);
    exec.backend_mut().flags.extend([GL_INVALID_OPERATION; crate::backend::MAX_ERROR_FLAGS + 1]);
    end_pump(&mut exec);
    assert!(exec.device_faulted());
    assert_eq!(exec.backend().checked.last().map(|&(_, ok)| ok), Some(false));
}

#[test]
fn destroy_and_fault_release_the_bindings_their_deletions_made() {
    // Task 3 review I1: deleting a context's objects binds shared ones
    // (the upload vertex array object); a release follows both deletions.
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    let releases = exec.backend().releases.len();
    handle(&mut exec, &control(SubmissionKind::ContextDestroy, 1), &[]);
    let after_destroy = exec.backend().releases.len();
    assert!(after_destroy > releases, "a destroy releases after its deletions");
    let destroyed_at = exec.backend().calls.iter().rposition(|c| matches!(c, Call::DestroyContext { context: 1 })).unwrap();
    assert!(*exec.backend().releases.last().unwrap() > destroyed_at);
    exec.backend_mut().raise_on = Some(|call| matches!(call, Call::ReadPixels { type_: tex::UNSIGNED_BYTE, .. }).then_some(GL_INVALID_OPERATION));
    let b = clear_and_read(2);
    handle(&mut exec, &with_write(2, 11, &b), &b);
    let faulted_at = exec.backend().calls.iter().rposition(|c| matches!(c, Call::DestroyContext { context: 2 })).unwrap();
    assert!(*exec.backend().releases.last().unwrap() > faulted_at, "a fault's deletions are released too");
}

#[test]
fn encode_completions_never_drops_one() {
    // Task 3 review M7: completions that do not fit answer None, so
    // ge_handle fails loudly instead of losing a waiter's answer.
    let done = vec![completion(CompletionKind::ContextLost, 1, 2, EPROTO); 3];
    let mut out = vec![0u8; 3 * COMPLETION_SIZE];
    assert_eq!(crate::encode_completions(&mut out, &done), Some(3 * COMPLETION_SIZE));
    assert_eq!(crate::encode_completions(&mut out[..2 * COMPLETION_SIZE], &done), None);
    assert_eq!(crate::encode_completions(&mut out, &[]), Some(0));
}

// --- kgpu BOs (slice 5 ruling G9) ---

const ARGB8888: u32 = 0x3432_5241;
const XBGR8888: u32 = 0x3432_4258;

/// A device BO record of `kind` with `payload`, as the kernel encodes it.
fn bo_record(kind: SubmissionKind, context: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 64];
    let n = encode_submission(&mut out, &SubmissionHeader { kind, context, seqno: 0 }, &[], &[], payload).unwrap();
    out.truncate(n);
    out
}

fn bo_create(bo: u32, width: u32, height: u32, fourcc: u32) -> Vec<u8> {
    let payload = wasm_posix_shared::kgpu::BoCreatePayload { bo, width, height, fourcc }.encode();
    bo_record(SubmissionKind::BoCreate, 0, &payload)
}

fn bo_destroy(bo: u32) -> Vec<u8> {
    bo_record(SubmissionKind::BoDestroy, 0, &wasm_posix_shared::kgpu::BoDestroyPayload { bo, pad: 0 }.encode())
}

/// A submit of `s` whose table lists kgpu BOs `(access, bo)` after one
/// WRITE memory entry.
fn submit_listing(context: u32, seqno: u64, s: &[u8], bos: &[(u32, u32)]) -> Vec<u8> {
    let dst = [ext(0x2000, 64)];
    let mut specs = vec![BufferSpec { access: KGPU_ACCESS_WRITE, bo: 0, extents: &dst }];
    specs.extend(bos.iter().map(|&(access, bo)| BufferSpec {
        access: access | wasm_posix_shared::kgpu::KGPU_ACCESS_BO,
        bo,
        extents: &[],
    }));
    let mut out = vec![0u8; 4096];
    let n = encode_submission(&mut out, &SubmissionHeader { kind: SubmissionKind::Submit, context, seqno },
        &[ext(0x1000, s.len() as u32)], &specs, &[]).unwrap();
    out.truncate(n);
    out
}

#[test]
fn bo_create_destroy_device_table() {
    let mut exec = recording();
    // A control record answers at once, naming no submission (ruling G3).
    assert_eq!(exec.handle_record(&bo_create(3, 64, 32, ARGB8888), &[]), Some(retired(0, 0)));
    assert_eq!(exec.handle_record(&bo_create(5, 8, 8, XBGR8888), &[]), Some(retired(0, 0)));
    assert_eq!(exec.bos().get(&3), Some(&Bo { width: 64, height: 32, rgb_only: false, stored: true }));
    assert_eq!(exec.bos().get(&5), Some(&Bo { width: 8, height: 8, rgb_only: true, stored: true }));
    assert_eq!(exec.handle_record(&bo_destroy(3), &[]), Some(retired(0, 0)));
    assert!(!exec.bos().contains_key(&3));
    assert_eq!(exec.backend().calls, vec![
        Call::BoCreate { bo: 3, width: 64, height: 32, rgb_only: false },
        Call::BoCreate { bo: 5, width: 8, height: 8, rgb_only: true },
        Call::BoDestroy { bo: 3 },
    ]);
    // Each ran as a device run, checked on both sides (review I1).
    assert_eq!(exec.backend().checks, vec![1, 2, 3]);
    assert!(!exec.device_faulted());
}

#[test]
fn a_restored_device_gives_each_bo_the_contents_its_checkpoint_kept() {
    let mut frozen = recording();
    frozen.handle_record(&bo_create(3, 64, 32, ARGB8888), &[]);
    frozen.handle_record(&bo_create(5, 8, 8, XBGR8888), &[]);
    frozen.handle_record(&bo_create(7, 4, 4, ARGB8888), &[]);
    let index = frozen.snapshot().unwrap();
    assert_eq!(frozen.backend().calls[3..], [
        Call::BoRead { bo: 3, width: 64, height: 32 },
        Call::BoRead { bo: 5, width: 8, height: 8 },
        Call::BoRead { bo: 7, width: 4, height: 4 },
    ]);
    assert!(!frozen.device_faulted());

    let mut exec = recording();
    assert!(!exec.restore(&index[..index.len() - 1]), "bytes that are no index");
    assert!(exec.restore(&index));
    // The replay of the kernel: BO 5 with another size, BO 7 not at all.
    exec.handle_record(&bo_create(3, 64, 32, ARGB8888), &[]);
    exec.handle_record(&bo_create(5, 8, 4, XBGR8888), &[]);
    create(&mut exec, 1);
    exec.handle_record(&bo_create(7, 4, 4, ARGB8888), &[]);
    let kept: Vec<_> =
        exec.backend().calls.iter().filter(|call| matches!(call, Call::BoFill { .. } | Call::SnapshotRelease)).collect();
    assert_eq!(kept, [&Call::BoFill { bo: 3, width: 64, height: 32, rgb_only: false, at: 0 }, &Call::SnapshotRelease]);
    assert!(!exec.device_faulted());
}

#[test]
fn a_snapshot_that_the_renderer_refuses_faults_the_device() {
    let mut frozen = recording();
    frozen.handle_record(&bo_create(3, 4, 4, ARGB8888), &[]);
    let index = frozen.snapshot().unwrap();
    frozen.backend_mut().raise_on = Some(|call| matches!(call, Call::BoRead { .. }).then_some(0x0501));
    assert_eq!(frozen.snapshot(), None);
    assert!(frozen.device_faulted());

    let mut exec = recording();
    exec.backend_mut().raise_on = Some(|call| matches!(call, Call::BoFill { .. }).then_some(0x0501));
    assert!(exec.restore(&index));
    assert_eq!(exec.handle_record(&bo_create(3, 4, 4, ARGB8888), &[]), None);
    assert!(exec.device_faulted());
}

/// The stream of a context that a checkpoint carries, for a submit of
/// `submit_listing` whose BO entries are an anchor, a frame and a BO for a
/// sibling: a 4x4 pbuffer, a window, a framebuffer object on a renderbuffer
/// that is a sibling, state, and the window and the object bound.
fn carried_stream(context: u32) -> Vec<u8> {
    stream(context, |e| {
        e.surface_create(1, 4, 4, 0, 0, 0).unwrap();
        for command in [
            Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 0 },
            Command::SurfaceColor { surface: WINDOW, buffer: 2 },
            rb_create(6),
            Command::RenderbufferFromBo { renderbuffer: 6, buffer: 3 },
            Command::FramebufferCreate { framebuffer: 7 },
            attach(7, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, 6, fb::RENDERBUFFER),
        ] {
            e.command(&command).unwrap();
        }
        // Two records: the second leaves the box of the first as it is.
        e.set_state(&StateBlock { scissor_box: Some([1, 1, 2, 2]), ..StateBlock::default() }).unwrap();
        e.set_state(&StateBlock { scissor_test: Some(true), ..StateBlock::default() }).unwrap();
        e.viewport(0, 0, 4, 4).unwrap();
        e.clear_color(0.2, 0.4, 0.6, 1.0).unwrap();
        e.surface_bind(WINDOW).unwrap();
        e.command(&Command::FramebufferBind { framebuffer: 7 }).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
    })
}

/// An executor with BOs 3, 4 and 5 whose context 1 ran `carried_stream`,
/// then `more`.
fn frozen_with(more: &[Command]) -> Executor<RecordingBackend> {
    let mut frozen = recording();
    with_bos(&mut frozen, &[3, 4, 5]);
    create(&mut frozen, 1);
    let listed = [(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4), (KGPU_ACCESS_WRITE, 5)];
    let s = carried_stream(1);
    assert_eq!(frozen.answer(&submit_listing(1, 1, &s, &listed), &s), retired(1, 1));
    if !more.is_empty() {
        let mut s = vec![0u8; 1 << 19];
        let mut e = Encoder::new(&mut s, 1);
        more.iter().for_each(|command| e.command(command).unwrap());
        let len = e.finish().unwrap();
        s.truncate(len);
        assert_eq!(frozen.answer(&submit_listing(1, 2, &s, &listed), &s), retired(1, 2));
    }
    frozen
}

/// A new executor that was started with the checkpoint of `frozen`, after
/// the kernel's replay made the BOs again.
fn restored_from(frozen: &mut Executor<RecordingBackend>) -> Executor<RecordingBackend> {
    let index = frozen.snapshot().unwrap();
    assert!(!frozen.device_faulted());
    let mut exec = recording();
    exec.backend_mut().snapshot = frozen.backend().snapshot.clone();
    assert!(exec.restore(&index));
    with_bos(&mut exec, &[3, 4, 5]);
    exec
}

#[test]
fn a_restored_context_is_made_again_from_its_checkpoint() {
    let mut frozen = frozen_with(&[]);
    let mut exec = restored_from(&mut frozen);
    assert!(frozen.backend().calls.contains(&Call::SurfaceRead { context: 1, surface: 1, width: 4, height: 4 }));
    let restore = control(SubmissionKind::ContextRestore, 1);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    let made = exec.backend().calls.iter().position(|call| *call == Call::CreateContext { context: 1 }).unwrap();
    let calls = &exec.backend().calls[made..];
    assert_eq!(calls[1], Call::SnapshotSource { on: true });
    // The color of the pbuffer comes from the snapshot bytes, after the
    // three BOs of 64 bytes each.
    assert!(calls.iter().any(|call| matches!(call,
        Call::TextureImage { context: 1, src: Some(src), .. } if src[..] == [ext(192, 64)])));
    for call in [
        Call::SurfaceBo {
            context: 1, surface: WINDOW, anchor: 3, width: 4, height: 4, rgb_only: false, depth_bits: 0,
            stencil_bits: 0, samples: 0,
        },
        Call::SurfaceColor { context: 1, surface: WINDOW, bo: Some(4) },
        Call::RenderbufferFromBo { context: 1, renderbuffer: 6, bo: 5 },
        Call::Scissor { context: 1, x: 1, y: 1, w: 2, h: 2 },
        Call::Viewport { context: 1, x: 0, y: 0, w: 4, h: 4 },
        Call::ClearColor { context: 1, rgba: [0.2, 0.4, 0.6, 1.0] },
        Call::BindSurface { context: 1, surface: WINDOW },
        Call::BindFramebuffer { context: 1, framebuffer: 7 },
        Call::SnapshotSource { on: false },
    ] {
        assert!(calls.contains(&call), "{call:?} in {calls:?}");
    }
    // The context holds what the frozen one held: the framebuffer object
    // on the sibling is the target, and every object has its name.
    let s = stream(1, |e| {
        e.clear(CLEAR_COLOR_BIT).unwrap();
        for command in [
            Command::FramebufferDestroy { framebuffer: 7 },
            Command::RenderbufferDestroy { renderbuffer: 6 },
            Command::SurfaceDestroy { surface: WINDOW },
            Command::SurfaceDestroy { surface: 1 },
        ] {
            e.command(&command).unwrap();
        }
    });
    assert_eq!(exec.answer(&submit_listing(1, 1, &s, &[(KGPU_ACCESS_WRITE, 5)]), &s), retired(1, 1));
    assert!(exec.backend().calls.contains(&Call::SnapshotRelease));
    assert!(!exec.device_faulted());
}

#[test]
fn a_restored_context_is_carried_by_the_next_checkpoint() {
    let mut exec = restored_from(&mut frozen_with(&[]));
    exec.handle_record(&control(SubmissionKind::ContextRestore, 1), &[]);
    let mut again = restored_from(&mut exec);
    let restore = control(SubmissionKind::ContextRestore, 1);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
}

#[test]
fn a_restored_context_whose_buffer_table_is_past_one_stream_takes_several() {
    let mut frozen = recording();
    let bos: Vec<u32> = (1..=100).collect();
    with_bos(&mut frozen, &bos);
    create(&mut frozen, 1);
    // Fifty windows, each with an anchor and a frame: a hundred entries.
    for window in 0..50 {
        let s = stream(1, |e| {
            e.command(&Command::SurfaceBo { surface: window + 1, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 0 }).unwrap();
            e.command(&Command::SurfaceColor { surface: window + 1, buffer: 2 }).unwrap();
        });
        let listed = [(KGPU_ACCESS_READ, 2 * window + 1), (KGPU_ACCESS_WRITE, 2 * window + 2)];
        let seqno = u64::from(window) + 1;
        assert_eq!(frozen.answer(&submit_listing(1, seqno, &s, &listed), &s), retired(1, seqno));
    }
    let index = frozen.snapshot().unwrap();
    let mut exec = recording();
    exec.backend_mut().snapshot = frozen.backend().snapshot.clone();
    assert!(exec.restore(&index));
    with_bos(&mut exec, &bos);
    let restore = control(SubmissionKind::ContextRestore, 1);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    let colors = exec.backend().calls.iter().filter(|call| matches!(call, Call::SurfaceColor { .. })).count();
    assert_eq!(colors, 50);
    // Two streams, each with its record, after the hundred BOs.
    assert_eq!(index.len(), 16 + 100 * 20 + 2 * 12);
}

#[test]
fn a_restored_context_gets_its_programs_with_their_uniform_values() {
    let restore = control(SubmissionKind::ContextRestore, 7);
    let restored_from = |frozen: &mut Executor<RecordingBackend>| {
        let index = frozen.snapshot().unwrap();
        let mut exec = recording();
        exec.backend_mut().snapshot = frozen.backend().snapshot.clone();
        assert!(exec.restore(&index));
        exec
    };
    let mut frozen = recording();
    create(&mut frozen, 7);
    let attributes = [(0, "_kpos")];
    let uniforms = [(0, "_ku", uni::FLOAT_VEC2), (3, "_ks", uni::SAMPLER_2D)];
    let memory = program_memory(&mut frozen, &attributes, &uniforms);
    // Program 6 is gone at the checkpoint.
    let commands = [
        Command::ProgramUse { program: 0 },
        create_program(5, 1, 2),
        create_program(6, 1, 2),
        Command::ProgramDestroy { program: 6 },
        Command::ProgramUse { program: 5 },
    ];
    assert_eq!(run_program(&mut frozen, 1, &commands, &memory), completion(CompletionKind::Retired, 7, 1, 0));
    let mut exec = restored_from(&mut frozen);
    let reads: Vec<Call> = frozen
        .backend()
        .calls
        .iter()
        .filter(|call| matches!(call, Call::SourceRead { .. } | Call::UniformRead { .. }))
        .cloned()
        .collect();
    assert_eq!(reads, [
        Call::SourceRead { context: 7, program: 5, fragment: false },
        Call::SourceRead { context: 7, program: 5, fragment: true },
        Call::UniformRead { context: 7, program: 5, location: 0, type_: uni::FLOAT_VEC2 },
        Call::UniformRead { context: 7, program: 5, location: 3, type_: uni::SAMPLER_2D },
    ]);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 7, 0, 0)));
    let made: Vec<Call> = exec
        .backend()
        .calls
        .iter()
        .filter(|call| matches!(call, Call::CreateProgram { .. } | Call::Uniform { .. } | Call::UseProgram { .. }))
        .cloned()
        .collect();
    // The sources are the first two bytes of the snapshot, and the recorder
    // answers each uniform with its location in every word.
    assert_eq!(made, [
        Call::CreateProgram {
            context: 7,
            program: 5,
            vertex: vec![ext(0, 1)],
            fragment: vec![ext(1, 1)],
            attributes: vec![(0, "_kpos".to_string())],
            uniforms: vec![(0, "_ku".to_string()), (3, "_ks".to_string())],
            varyings: vec![],
            mode: 0,
            blocks: vec![],
        },
        Call::Uniform { context: 7, program: 5, location: 0, count: 1, type_: uni::FLOAT_VEC2, values: vec![0, 0] },
        Call::Uniform { context: 7, program: 5, location: 3, count: 1, type_: uni::SAMPLER_2D, values: vec![3] },
        Call::UseProgram { context: 7, program: 5 },
    ]);
    // The next checkpoint carries the program again, and the context
    // holds it under its name, in use.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 7, 0, 0)));
    let memory = program_memory(&mut again, &attributes, &uniforms);
    assert_eq!(run_program(&mut again, 1, &[create_program(5, 1, 2)], &memory).status, EEXIST);

    // Interface tables past the budget of one context: it is not carried.
    let mut frozen = recording();
    create(&mut frozen, 7);
    let names: Vec<String> = (0..300).map(|i| format!("_k{}{i}", "a".repeat(1000))).collect();
    let uniforms: Vec<(u32, &str, u32)> = (0..).zip(&names).map(|(l, name)| (l, name.as_str(), uni::FLOAT)).collect();
    let memory = program_memory(&mut frozen, &attributes, &uniforms);
    assert_eq!(run_program(&mut frozen, 1, &[create_program(5, 1, 300)], &memory), completion(CompletionKind::Retired, 7, 1, 0));
    let mut exec = restored_from(&mut frozen);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextLost, 7, 0, EIO)));
    assert!(!frozen.backend().calls.iter().any(|call| matches!(call, Call::SourceRead { .. })));
}

/// A `BufferData` that names no bytes.
fn store(buffer: u32, size: u32, usage: u32, target: u32) -> Command {
    Command::BufferData { buffer, size, usage, src: buf::NO_SOURCE, target, src_offset: 0 }
}

#[test]
fn a_restored_context_gets_its_buffers_with_their_stores() {
    let mut frozen = frozen_with(&[
        Command::BufferCreate { buffer: 9 },
        store(9, 8, buf::STREAM_DRAW, buf::ELEMENT_ARRAY_BUFFER),
        Command::BufferCreate { buffer: 10 },
        store(10, 8, buf::STATIC_DRAW, buf::ELEMENT_ARRAY_BUFFER),
        Command::BufferCreate { buffer: 11 },
        store(11, 4, buf::STATIC_DRAW, buf::ARRAY_BUFFER),
        // The copy gives buffer 10 its other-data twin too.
        Command::BufferCopy { read: 10, write: 11, read_offset: 0, write_offset: 0, size: 4 },
        Command::BufferCreate { buffer: 12 },
        store(12, 0, buf::STATIC_DRAW, buf::ARRAY_BUFFER),
        Command::BufferCreate { buffer: 13 },
    ]);
    let mut exec = restored_from(&mut frozen);
    let (other, element) = (Twin::Other, Twin::Element);
    let reads: Vec<Call> =
        frozen.backend().calls.iter().filter(|call| matches!(call, Call::StoreRead { .. })).cloned().collect();
    assert_eq!(reads, [
        Call::StoreRead { context: 1, buffer: 9, twin: element, size: 8 },
        Call::StoreRead { context: 1, buffer: 10, twin: other, size: 8 },
        Call::StoreRead { context: 1, buffer: 11, twin: other, size: 4 },
    ]);
    let restore = control(SubmissionKind::ContextRestore, 1);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    let made: Vec<Call> = exec
        .backend()
        .calls
        .iter()
        .filter(|call| matches!(call, Call::CreateBuffer { .. } | Call::BufferData { .. }))
        .cloned()
        .collect();
    // The stores come from the snapshot bytes, after the three BOs and
    // the pbuffer of 64 bytes each. A buffer with no twin gets none.
    let data = |buffer, twin, size, usage, src| Call::BufferData { context: 1, buffer, twin, size, usage, src };
    assert_eq!(made, [
        Call::CreateBuffer { context: 1, buffer: 9, twin: element },
        data(9, element, 8, buf::STREAM_DRAW, Some(vec![ext(256, 8)])),
        Call::CreateBuffer { context: 1, buffer: 10, twin: other },
        data(10, other, 8, buf::STATIC_DRAW, Some(vec![ext(264, 8)])),
        Call::CreateBuffer { context: 1, buffer: 11, twin: other },
        data(11, other, 4, buf::STATIC_DRAW, Some(vec![ext(272, 4)])),
        Call::CreateBuffer { context: 1, buffer: 12, twin: other },
        data(12, other, 0, buf::STATIC_DRAW, None),
    ]);
    // The next checkpoint carries them again, and a store that the
    // renderer refuses to read faults the device.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    frozen.backend_mut().raise_on = Some(|call| matches!(call, Call::StoreRead { .. }).then_some(0x0501));
    assert_eq!(frozen.snapshot(), None);
    assert!(frozen.device_faulted());
    // Each buffer has its name and the size of its store.
    let s = stream(1, |e| {
        e.command(&Command::BufferCopy { read: 9, write: 10, read_offset: 0, write_offset: 0, size: 8 }).unwrap();
        (9..=13).for_each(|buffer| e.command(&Command::BufferDestroy { buffer }).unwrap());
    });
    assert_eq!(exec.answer(&submit_listing(1, 1, &s, &[]), &s), retired(1, 1));
}

#[test]
fn a_restored_context_gets_its_vertex_array_state() {
    let integers = kgpu_stream::AttribIPointer { index: 1, buffer: 9, size: 2, type_: vtx::INT, stride: 8, offset: 0 };
    let mut frozen = frozen_with(&[
        Command::BufferCreate { buffer: 9 },
        Command::BufferCreate { buffer: 10 },
        Command::AttribPointer(pointer(0, 10)),
        Command::AttribPointer(pointer(0, 9)),
        Command::AttribEnable { index: 0, enabled: true },
        Command::AttribIPointer(integers),
        Command::AttribDivisor { index: 1, divisor: 3 },
        Command::AttribCurrentI { index: 1, unsigned: true, value: [1, 2, 3, 4] },
        Command::AttribCurrent { index: 2, value: [0.25, 0.5, -2.0, 1.0] },
        // Array 3 is detached and the buffer of array 4 is gone: each reads
        // no buffer, and only a detach disables the array.
        Command::AttribPointer(pointer(3, 9)),
        Command::AttribEnable { index: 3, enabled: true },
        Command::AttribDetach { index: 3 },
        Command::AttribPointer(pointer(4, 10)),
        Command::AttribEnable { index: 4, enabled: true },
        Command::BufferDestroy { buffer: 10 },
        Command::AttribEnable { index: 5, enabled: true },
        Command::AttribEnable { index: 5, enabled: false },
    ]);
    let restore = control(SubmissionKind::ContextRestore, 1);
    let set = |exec: &Executor<RecordingBackend>| -> Vec<Call> {
        let attrib = |call: &&Call| {
            matches!(
                call,
                Call::AttribPointer { .. }
                    | Call::AttribIPointer { .. }
                    | Call::AttribEnable { .. }
                    | Call::AttribDivisor { .. }
                    | Call::AttribCurrent { .. }
                    | Call::AttribCurrentI { .. }
                    | Call::AttribDetach { .. }
            )
        };
        exec.backend().calls.iter().filter(attrib).cloned().collect()
    };
    let state = [
        Call::AttribPointer { context: 1, pointer: pointer(0, 9) },
        Call::AttribEnable { context: 1, index: 0, enabled: true },
        Call::AttribIPointer { context: 1, pointer: integers },
        Call::AttribDivisor { context: 1, index: 1, divisor: 3 },
        Call::AttribCurrentI { context: 1, index: 1, unsigned: true, value: [1, 2, 3, 4] },
        Call::AttribCurrent { context: 1, index: 2, value: [0.25, 0.5, -2.0, 1.0] },
        Call::AttribEnable { context: 1, index: 4, enabled: true },
    ];
    let mut exec = restored_from(&mut frozen);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(set(&exec), state);
    // The next checkpoint carries the state again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(set(&again), state);
}

/// A `TextureImage` of RGBA bytes that names no bytes.
fn rgba(texture: u32, level: i32, width: i32, height: i32) -> Command {
    let image = image(texture, tex::TEXTURE_2D, width, height, tex::NO_BUFFER);
    Command::TextureImage(TextureImage { level, internalformat: tex::RGBA, format: tex::RGBA, ..image })
}

fn texture_2d(texture: u32) -> Command {
    Command::TextureCreate { texture, target: tex::TEXTURE_2D }
}

#[test]
fn a_restored_context_gets_its_textures_with_their_texels_and_its_units() {
    let mut frozen = frozen_with(&[
        texture_2d(9),
        rgba(9, 0, 4, 2),
        Command::GenerateMipmap { texture: 9 },
        Command::TextureParam { texture: 9, pname: tex::TEXTURE_MIN_FILTER, value: tex::NEAREST },
        Command::TextureParam { texture: 9, pname: tex::TEXTURE_MIN_FILTER, value: tex::LINEAR },
        // Texture 10 had an image before it became a sibling of BO 4.
        texture_2d(10),
        rgba(10, 0, 1, 1),
        Command::TextureFromBo { texture: 10, buffer: 2 },
        texture_2d(11),
        rgba(11, 0, 0, 0),
        texture_2d(12),
        rgba(12, 0, 1, 1),
        Command::TextureBind { unit: 0, target: tex::TEXTURE_2D, texture: 9 },
        Command::TextureBind { unit: 1, target: tex::TEXTURE_2D, texture: 10 },
        Command::TextureBindBlack { unit: 2, target: tex::TEXTURE_2D, kind: 1 },
        Command::TextureBind { unit: 3, target: tex::TEXTURE_2D, texture: 12 },
        Command::TextureDestroy { texture: 12 },
        Command::SamplerBind { unit: 0, sampler: 0 },
        // No BO is the target, so only the sibling in a unit names BO 4.
        Command::SurfaceBind { surface: 1 },
        Command::FramebufferBind { framebuffer: 0 },
    ]);
    let restore = control(SubmissionKind::ContextRestore, 1);
    let mut exec = restored_from(&mut frozen);
    let reads: Vec<Call> =
        frozen.backend().calls.iter().filter(|call| matches!(call, Call::TextureRead { .. })).cloned().collect();
    let read = |level, width, height| Call::TextureRead {
        context: 1, texture: 9, face: tex::TEXTURE_2D, level, layer: 0, width, height,
        texels: (tex::RGBA, tex::UNSIGNED_BYTE),
    };
    assert_eq!(reads, [
        read(0, 4, 2),
        read(1, 2, 1),
        read(2, 1, 1),
    ]);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    // The texture that carries the color of the pbuffer is gone first.
    let calls = &exec.backend().calls;
    let scratch = calls.iter().position(|call| matches!(call, Call::DestroyTexture { .. })).unwrap();
    let made: Vec<Call> = calls[scratch + 1..]
        .iter()
        .filter_map(|call| match call {
            Call::TextureImage { context, image, src } => Some(Call::TextureImage {
                context: *context,
                image: TextureImage { buffer: 0, ..*image },
                src: src.clone(),
            }),
            Call::CreateTexture { .. }
            | Call::TextureParam { .. }
            | Call::TextureFromBo { .. }
            | Call::TextureBind { .. }
            | Call::TextureBindBlack { .. } => Some(call.clone()),
            _ => None,
        })
        .collect();
    // The texels come from the snapshot bytes, after the three BOs and the
    // pbuffer of 64 bytes each. An empty image has none.
    let level = |texture, level, width, height, src| {
        let Command::TextureImage(image) = rgba(texture, level, width, height) else { unreachable!() };
        Call::TextureImage { context: 1, image: TextureImage { buffer: 0, ..image }, src }
    };
    let create = |texture| Call::CreateTexture { context: 1, texture, target: tex::TEXTURE_2D };
    assert_eq!(made, [
        create(9),
        level(9, 0, 4, 2, Some(vec![ext(256, 32)])),
        level(9, 1, 2, 1, Some(vec![ext(288, 8)])),
        level(9, 2, 1, 1, Some(vec![ext(296, 4)])),
        Call::TextureParam { context: 1, texture: 9, pname: tex::TEXTURE_MIN_FILTER, value: tex::LINEAR },
        create(10),
        Call::TextureFromBo { context: 1, texture: 10, bo: 4 },
        create(11),
        level(11, 0, 0, 0, None),
        Call::TextureBind { context: 1, unit: 0, target: tex::TEXTURE_2D, texture: 9 },
        Call::TextureBind { context: 1, unit: 1, target: tex::TEXTURE_2D, texture: 10 },
        Call::TextureBindBlack { context: 1, unit: 2, target: tex::TEXTURE_2D, kind: 1 },
        Call::TextureBind { context: 1, unit: 3, target: tex::TEXTURE_2D, texture: 0 },
    ]);
    // The next checkpoint carries them again, and texels that the renderer
    // refuses to read fault the device.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    frozen.backend_mut().raise_on = Some(|call| matches!(call, Call::TextureRead { .. }).then_some(0x0501));
    assert_eq!(frozen.snapshot(), None);
    assert!(frozen.device_faulted());
}

#[test]
fn a_restored_context_gets_its_samplers_with_their_parameters() {
    let param = |sampler, value| Command::SamplerParam { sampler, pname: tex::TEXTURE_MIN_FILTER, value };
    let mut frozen = frozen_with(&[
        Command::SamplerCreate { sampler: 9 },
        param(9, tex::NEAREST),
        param(9, tex::LINEAR),
        Command::SamplerCreate { sampler: 10 },
        Command::SamplerCreate { sampler: 11 },
        param(11, tex::NEAREST),
        Command::SamplerBind { unit: 0, sampler: 9 },
        Command::SamplerBind { unit: 1, sampler: 10 },
        Command::SamplerBind { unit: 1, sampler: 0 },
        Command::SamplerBind { unit: 2, sampler: 10 },
        Command::SamplerBind { unit: 3, sampler: 11 },
        Command::SamplerDestroy { sampler: 11 },
    ]);
    let restore = control(SubmissionKind::ContextRestore, 1);
    let made = |exec: &Executor<RecordingBackend>| -> Vec<Call> {
        let sampler = |call: &&Call| {
            matches!(call, Call::CreateSampler { .. } | Call::SamplerParam { .. } | Call::SamplerBind { .. })
        };
        exec.backend().calls.iter().filter(sampler).cloned().collect()
    };
    let state = [
        Call::CreateSampler { context: 1, sampler: 9 },
        Call::SamplerParam { context: 1, sampler: 9, pname: tex::TEXTURE_MIN_FILTER, value: tex::LINEAR },
        Call::CreateSampler { context: 1, sampler: 10 },
        Call::SamplerBind { context: 1, unit: 0, sampler: 9 },
        Call::SamplerBind { context: 1, unit: 2, sampler: 10 },
    ];
    let mut exec = restored_from(&mut frozen);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(made(&exec), state);
    // The next checkpoint carries them again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(made(&again), state);
    // The parameters of its samplers are at the budget of one context, and
    // the end of a sampler gives room for one more.
    let full = (1..=4096).flat_map(|sampler| {
        let mag = Command::SamplerParam { sampler, pname: tex::TEXTURE_MAG_FILTER, value: tex::NEAREST };
        [Command::SamplerCreate { sampler }, param(sampler, tex::NEAREST), mag]
    });
    let more = Command::SamplerParam { sampler: 2, pname: tex::TEXTURE_WRAP_S, value: tex::CLAMP_TO_EDGE };
    let past: Vec<Command> = full.clone().chain([more]).collect();
    let mut exec = restored_from(&mut frozen_with(&past));
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextLost, 1, 0, EIO)));
    let within: Vec<Command> = full.chain([Command::SamplerDestroy { sampler: 1 }, more]).collect();
    let mut exec = restored_from(&mut frozen_with(&within));
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
}

fn copied(texture: u32) -> TextureCopy {
    TextureCopy {
        texture, face: tex::TEXTURE_2D, level: 0, internalformat: tex::RGBA, x: 0, y: 0, width: 1, height: 1,
        flip_y: false,
    }
}

/// The calls that made the textures of a restored context again, after
/// the texture that carries the color of the pbuffer is gone. The texels
/// follow each other in the snapshot bytes, so each call names where its
/// texels begin from those of the first image.
fn textures_made(exec: &Executor<RecordingBackend>) -> Vec<Call> {
    let calls = &exec.backend().calls;
    let scratch = calls.iter().position(|call| matches!(call, Call::DestroyTexture { .. })).unwrap();
    let texture = |call: &&Call| {
        matches!(
            call,
            Call::CreateTexture { .. }
                | Call::TextureImage { .. }
                | Call::TexStorage { .. }
                | Call::TextureSubImage { .. }
                | Call::TextureParam { .. }
                | Call::TextureBind { .. }
        )
    };
    let mut made: Vec<Call> = calls[scratch + 1..].iter().filter(texture).cloned().collect();
    let mut first = None;
    for call in &mut made {
        let src = match call {
            Call::TextureImage { src: Some(src), .. } | Call::TextureSubImage { src, .. } => src,
            _ => continue,
        };
        src[0].offset -= *first.get_or_insert(src[0].offset);
    }
    made
}

fn storage_2d(texture: u32, levels: i32, internalformat: u32, size: i32) -> kgpu_stream::TexStorage {
    kgpu_stream::TexStorage {
        texture, target: tex::TEXTURE_2D, levels, internalformat, width: size, height: size, depth: 1,
    }
}

#[test]
fn a_restored_context_gets_its_sized_images_and_its_storage() {
    let sized = |texture, internalformat, width, height| {
        let image = tex_image(texture, tex::TEXTURE_2D, internalformat, tex::RGBA, tex::UNSIGNED_BYTE, tex::NO_BUFFER);
        TexImage { width, height, ..image }
    };
    let storage = storage_2d(10, 2, tex::RGBA8, 4);
    let mut frozen = frozen_with(&[
        // The maximum level ends the images that the renderer makes.
        texture_2d(9),
        Command::TexImage(sized(9, tex::RGBA8, 4, 2)),
        Command::TextureParam { texture: 9, pname: tex::TEXTURE_MAX_LEVEL, value: 1 },
        Command::GenerateMipmap { texture: 9 },
        // A storage takes the place of each image, has its two images, and
        // gets no more.
        texture_2d(10),
        Command::TexImage(TexImage { level: 3, ..sized(10, tex::RGBA8, 1, 1) }),
        Command::TexStorage(storage),
        Command::GenerateMipmap { texture: 10 },
        texture_2d(11),
        Command::TexImage(sized(11, tex::RGBA, 1, 1)),
        // The renderer makes the smaller images from that of the base level.
        texture_2d(12),
        Command::TexImage(TexImage { level: 1, ..sized(12, tex::RGBA8, 2, 2) }),
        Command::TextureParam { texture: 12, pname: tex::TEXTURE_BASE_LEVEL, value: 1 },
        Command::GenerateMipmap { texture: 12 },
        // A copy into an image of RGBA8, and one of RGBA from a window.
        texture_2d(13),
        Command::TextureCopy(TextureCopy { internalformat: tex::RGBA8, ..copied(13) }),
        Command::FramebufferBind { framebuffer: 0 },
        texture_2d(14),
        Command::TextureCopy(TextureCopy { flip_y: true, ..copied(14) }),
        // Images of RGB bytes, with and without a storage.
        texture_2d(15),
        Command::TextureImage(image(15, tex::TEXTURE_2D, 2, 1, tex::NO_BUFFER)),
        texture_2d(16),
        Command::TexStorage(storage_2d(16, 1, tex::RGB8, 1)),
    ]);
    let restore = control(SubmissionKind::ContextRestore, 1);
    // Each image has its own entry of the stream, after the three of the
    // surfaces.
    let create = |texture| Call::CreateTexture { context: 1, texture, target: tex::TEXTURE_2D };
    let image = |texture, level, internalformat, width, height, buffer, at| Call::TextureImage {
        context: 1,
        image: TextureImage { level, buffer, ..texture_image(&sized(texture, internalformat, width, height)) },
        src: Some(vec![ext(at, width as u32 * height as u32 * 4)]),
    };
    let sub = |level, width, height, buffer, at| Call::TextureSubImage {
        context: 1,
        image: TextureSubImage {
            texture: 10, face: tex::TEXTURE_2D, level, x: 0, y: 0, width, height, format: tex::RGBA,
            type_: tex::UNSIGNED_BYTE, buffer, buffer_offset: 0,
        },
        src: vec![ext(at, width as u32 * height as u32 * 4)],
    };
    let state = [
        create(9),
        image(9, 0, tex::RGBA8, 4, 2, 3, 0),
        image(9, 1, tex::RGBA8, 2, 1, 4, 32),
        Call::TextureParam { context: 1, texture: 9, pname: tex::TEXTURE_MAX_LEVEL, value: 1 },
        create(10),
        Call::TexStorage { context: 1, storage },
        sub(0, 4, 4, 5, 40),
        sub(1, 2, 2, 6, 104),
        create(11),
        image(11, 0, tex::RGBA, 1, 1, 7, 120),
        create(12),
        image(12, 1, tex::RGBA8, 2, 2, 8, 124),
        image(12, 2, tex::RGBA8, 1, 1, 9, 140),
        Call::TextureParam { context: 1, texture: 12, pname: tex::TEXTURE_BASE_LEVEL, value: 1 },
        create(13),
        image(13, 0, tex::RGBA8, 1, 1, 10, 144),
        create(14),
        image(14, 0, tex::RGBA, 1, 1, 11, 148),
        create(15),
        Call::TextureImage {
            context: 1,
            image: crate::tests::image(15, tex::TEXTURE_2D, 2, 1, 12),
            src: Some(vec![ext(152, 6)]),
        },
        create(16),
        Call::TexStorage { context: 1, storage: storage_2d(16, 1, tex::RGB8, 1) },
        Call::TextureSubImage {
            context: 1,
            image: TextureSubImage {
                texture: 16, face: tex::TEXTURE_2D, level: 0, x: 0, y: 0, width: 1, height: 1, format: tex::RGB,
                type_: tex::UNSIGNED_BYTE, buffer: 13, buffer_offset: 0,
            },
            src: vec![ext(158, 3)],
        },
    ];
    let mut exec = restored_from(&mut frozen);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(textures_made(&exec), state);
    // The next checkpoint carries them again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(textures_made(&again), state);
}

/// The texture, the internal format (0 for a storage), the format, the
/// type and the bytes of each image that a restore writes.
fn written(exec: &Executor<RecordingBackend>) -> Vec<(u32, u32, u32, u32, u32)> {
    let image = |call: Call| match call {
        Call::TextureImage { image: i, src: Some(src), .. } => {
            Some((i.texture, i.internalformat, i.format, i.type_, src[0].len))
        }
        Call::TextureSubImage { image: i, src, .. } => Some((i.texture, 0, i.format, i.type_, src[0].len)),
        _ => None,
    };
    textures_made(exec).into_iter().filter_map(image).collect()
}

#[test]
fn a_restored_context_gets_its_images_of_each_format_of_bytes_packed_shorts_half_floats_and_floats() {
    let (short_565, short_4444, short_5551) =
        (tex::UNSIGNED_SHORT_5_6_5, tex::UNSIGNED_SHORT_4_4_4_4, tex::UNSIGNED_SHORT_5_5_5_1);
    let mut frozen = frozen_with(&[
        texture_2d(9),
        Command::TextureImage(image_of(9, tex::RGB, short_565, 2, 1)),
        texture_2d(10),
        Command::TextureImage(image_of(10, tex::RGBA, short_4444, 2, 1)),
        texture_2d(11),
        Command::TextureImage(image_of(11, tex::RGBA, short_5551, 2, 1)),
        texture_2d(12),
        Command::TextureImage(image_of(12, tex::RED, tex::UNSIGNED_BYTE, 2, 1)),
        texture_2d(13),
        Command::TextureImage(image_of(13, tex::RG, tex::UNSIGNED_BYTE, 2, 1)),
        // A sized image gets texels of the type of its own format, whatever
        // the type of the texels that made it.
        texture_2d(14),
        Command::TexImage(tex_image(14, tex::TEXTURE_2D, tex::RGB565, tex::RGB, tex::UNSIGNED_BYTE, tex::NO_BUFFER)),
        texture_2d(15),
        Command::TexStorage(storage_2d(15, 1, tex::RG8, 1)),
        texture_2d(16),
        Command::TextureCopy(TextureCopy { internalformat: tex::RGB5_A1, ..copied(16) }),
        texture_2d(17),
        Command::TextureImage(image_of(17, tex::LUMINANCE, tex::UNSIGNED_BYTE, 2, 1)),
        texture_2d(18),
        Command::TextureImage(image_of(18, tex::ALPHA, tex::UNSIGNED_BYTE, 2, 1)),
        texture_2d(19),
        Command::TextureImage(image_of(19, tex::LUMINANCE_ALPHA, tex::UNSIGNED_BYTE, 2, 1)),
        texture_2d(20),
        Command::TextureImage(image_of(20, tex::RGBA, tex::HALF_FLOAT_OES, 2, 1)),
        texture_2d(21),
        Command::TextureImage(image_of(21, tex::RED, tex::HALF_FLOAT_OES, 2, 1)),
        texture_2d(22),
        Command::TextureImage(image_of(22, tex::RG, tex::HALF_FLOAT_OES, 2, 1)),
        texture_2d(23),
        Command::TexImage(tex_image(23, tex::TEXTURE_2D, tex::RGBA16F, tex::RGBA, tex::FLOAT, tex::NO_BUFFER)),
        texture_2d(24),
        Command::TexStorage(storage_2d(24, 1, tex::R16F, 1)),
        texture_2d(25),
        Command::TexImage(tex_image(25, tex::TEXTURE_2D, tex::RGBA32F, tex::RGBA, tex::FLOAT, tex::NO_BUFFER)),
        texture_2d(26),
        Command::TexStorage(storage_2d(26, 1, tex::R32F, 1)),
        texture_2d(27),
        Command::TexImage(tex_image(27, tex::TEXTURE_2D, tex::RG32F, tex::RG, tex::FLOAT, tex::NO_BUFFER)),
    ]);
    let restore = control(SubmissionKind::ContextRestore, 1);
    let state = [
        (9, tex::RGB, tex::RGB, short_565, 4),
        (10, tex::RGBA, tex::RGBA, short_4444, 4),
        (11, tex::RGBA, tex::RGBA, short_5551, 4),
        // The executor gives the renderer a sized format for red and for
        // red-green.
        (12, tex::R8, tex::RED, tex::UNSIGNED_BYTE, 2),
        (13, tex::RG8, tex::RG, tex::UNSIGNED_BYTE, 4),
        (14, tex::RGB565, tex::RGB, short_565, 8),
        (15, 0, tex::RG, tex::UNSIGNED_BYTE, 2),
        (16, tex::RGB5_A1, tex::RGBA, short_5551, 2),
        (17, tex::LUMINANCE, tex::LUMINANCE, tex::UNSIGNED_BYTE, 2),
        (18, tex::ALPHA, tex::ALPHA, tex::UNSIGNED_BYTE, 2),
        (19, tex::LUMINANCE_ALPHA, tex::LUMINANCE_ALPHA, tex::UNSIGNED_BYTE, 4),
        // The executor gives the renderer a sized format for half floats,
        // and the type that WebGL 2 has for them.
        (20, tex::RGBA16F, tex::RGBA, tex::HALF_FLOAT, 16),
        (21, tex::R16F, tex::RED, tex::HALF_FLOAT, 4),
        (22, tex::RG16F, tex::RG, tex::HALF_FLOAT, 8),
        (23, tex::RGBA16F, tex::RGBA, tex::HALF_FLOAT, 32),
        (24, 0, tex::RED, tex::HALF_FLOAT, 2),
        (25, tex::RGBA32F, tex::RGBA, tex::FLOAT, 64),
        (26, 0, tex::RED, tex::FLOAT, 4),
        (27, tex::RG32F, tex::RG, tex::FLOAT, 32),
    ];
    let mut exec = restored_from(&mut frozen);
    let read = |call: &Call| match *call {
        Call::TextureRead { texture, texels: (format, type_), .. } => Some((texture, (format, tex::webgl_type(type_)))),
        _ => None,
    };
    let reads: Vec<(u32, (u32, u32))> = frozen.backend().calls.iter().filter_map(read).collect();
    assert_eq!(reads, state.map(|(texture, _, format, type_, _)| (texture, (format, type_))));
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(written(&exec), state);
    // The next checkpoint carries them again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(written(&again), state);
}

#[test]
fn a_restored_context_gets_its_images_of_integers_of_rgb10_a2_and_of_srgb8_alpha8() {
    let packed = tex::UNSIGNED_INT_2_10_10_10_REV;
    // The internal format, and the format, the type and the bytes of one
    // of its texels.
    let formats = [
        (tex::R8I, tex::RED_INTEGER, tex::BYTE, 1),
        (tex::R8UI, tex::RED_INTEGER, tex::UNSIGNED_BYTE, 1),
        (tex::R16I, tex::RED_INTEGER, tex::SHORT, 2),
        (tex::R16UI, tex::RED_INTEGER, tex::UNSIGNED_SHORT, 2),
        (tex::R32I, tex::RED_INTEGER, tex::INT, 4),
        (tex::R32UI, tex::RED_INTEGER, tex::UNSIGNED_INT, 4),
        (tex::RG8I, tex::RG_INTEGER, tex::BYTE, 2),
        (tex::RG8UI, tex::RG_INTEGER, tex::UNSIGNED_BYTE, 2),
        (tex::RG16I, tex::RG_INTEGER, tex::SHORT, 4),
        (tex::RG16UI, tex::RG_INTEGER, tex::UNSIGNED_SHORT, 4),
        (tex::RG32I, tex::RG_INTEGER, tex::INT, 8),
        (tex::RG32UI, tex::RG_INTEGER, tex::UNSIGNED_INT, 8),
        (tex::RGBA8I, tex::RGBA_INTEGER, tex::BYTE, 4),
        (tex::RGBA8UI, tex::RGBA_INTEGER, tex::UNSIGNED_BYTE, 4),
        (tex::RGBA16I, tex::RGBA_INTEGER, tex::SHORT, 8),
        (tex::RGBA16UI, tex::RGBA_INTEGER, tex::UNSIGNED_SHORT, 8),
        (tex::RGBA32I, tex::RGBA_INTEGER, tex::INT, 16),
        (tex::RGBA32UI, tex::RGBA_INTEGER, tex::UNSIGNED_INT, 16),
        (tex::RGB10_A2UI, tex::RGBA_INTEGER, packed, 4),
        (tex::RGB10_A2, tex::RGBA, packed, 4),
        (tex::SRGB8_ALPHA8, tex::RGBA, tex::UNSIGNED_BYTE, 4),
    ];
    // Each format has an image of 2x2 texels, then a storage of one texel.
    let image = |at: usize| 9 + 2 * at as u32;
    let made: Vec<Command> = formats
        .iter()
        .enumerate()
        .flat_map(|(at, &(internalformat, format, type_, _))| {
            [
                texture_2d(image(at)),
                Command::TexImage(tex_image(image(at), tex::TEXTURE_2D, internalformat, format, type_, tex::NO_BUFFER)),
                texture_2d(image(at) + 1),
                Command::TexStorage(storage_2d(image(at) + 1, 1, internalformat, 1)),
            ]
        })
        .collect();
    let state: Vec<(u32, u32, u32, u32, u32)> = formats
        .iter()
        .enumerate()
        .flat_map(|(at, &(internalformat, format, type_, bytes))| {
            [(image(at), internalformat, format, type_, 4 * bytes), (image(at) + 1, 0, format, type_, bytes)]
        })
        .collect();
    let restore = control(SubmissionKind::ContextRestore, 1);
    let mut frozen = frozen_with(&made);
    let mut exec = restored_from(&mut frozen);
    let read = |call: &Call| match *call {
        Call::TextureRead { texture, texels, .. } => Some((texture, texels)),
        _ => None,
    };
    let reads: Vec<(u32, (u32, u32))> = frozen.backend().calls.iter().filter_map(read).collect();
    let texels: Vec<(u32, (u32, u32))> = state.iter().map(|&(texture, _, format, type_, _)| (texture, (format, type_))).collect();
    assert_eq!(reads, texels);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(written(&exec), state);
    // The next checkpoint carries them again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(written(&again), state);
}

#[test]
fn a_restored_context_gets_its_copies_with_the_components_of_their_source() {
    let (short_565, short_4444, short_5551) =
        (tex::UNSIGNED_SHORT_5_6_5, tex::UNSIGNED_SHORT_4_4_4_4, tex::UNSIGNED_SHORT_5_5_5_1);
    let copy = |texture, internalformat| Command::TextureCopy(TextureCopy { internalformat, ..copied(texture) });
    let mut frozen = frozen_with(&[
        // Framebuffer object 7 holds a sibling of a BO.
        texture_2d(20),
        copy(20, tex::RGBA),
        // The read buffer of framebuffer object 9 is a renderbuffer of
        // RGBA4, then a texture of 5-5-5-1 texels.
        rb_create(8),
        rb_storage(8, fb::RGBA4, 1, 1),
        texture_2d(10),
        Command::TextureImage(image_of(10, tex::RGBA, short_5551, 1, 1)),
        Command::FramebufferCreate { framebuffer: 9 },
        attach(9, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, 8, fb::RENDERBUFFER),
        attach(9, fb::COLOR_ATTACHMENT1, fb::TEXTURE, 10, tex::TEXTURE_2D),
        Command::FramebufferBind { framebuffer: 9 },
        texture_2d(21),
        copy(21, tex::RGBA),
        texture_2d(22),
        copy(22, tex::RGB),
        texture_2d(23),
        copy(23, tex::LUMINANCE),
        Command::FramebufferBuffers { framebuffer: 9, draw: 0b0001, read: fb::COLOR_ATTACHMENT1 },
        texture_2d(24),
        copy(24, tex::RGBA),
        // The window.
        Command::FramebufferBind { framebuffer: 0 },
        texture_2d(25),
        copy(25, tex::RGB),
        // A texture that is a sibling of BO 5.
        texture_2d(11),
        Command::TextureFromBo { texture: 11, buffer: 2 },
        attach(9, fb::COLOR_ATTACHMENT1, fb::TEXTURE, 11, tex::TEXTURE_2D),
        Command::FramebufferBind { framebuffer: 9 },
        texture_2d(26),
        copy(26, tex::RGBA),
    ]);
    let restore = control(SubmissionKind::ContextRestore, 1);
    let state = [
        (20, tex::RGBA, tex::RGBA, tex::UNSIGNED_BYTE, 4),
        (21, tex::RGBA, tex::RGBA, short_4444, 2),
        (22, tex::RGB, tex::RGB, short_565, 2),
        (23, tex::LUMINANCE, tex::LUMINANCE, tex::UNSIGNED_BYTE, 1),
        (24, tex::RGBA, tex::RGBA, short_5551, 2),
        (25, tex::RGB, tex::RGB, tex::UNSIGNED_BYTE, 3),
        (26, tex::RGBA, tex::RGBA, tex::UNSIGNED_BYTE, 4),
    ];
    let copies = |exec: &Executor<RecordingBackend>| -> Vec<(u32, u32, u32, u32, u32)> {
        written(exec).into_iter().filter(|image| (20..=26).contains(&image.0)).collect()
    };
    let mut exec = restored_from(&mut frozen);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(copies(&exec), state);
    // The next checkpoint carries them again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(copies(&again), state);
}

#[test]
fn a_restored_context_gets_its_3d_and_2d_array_textures_with_each_layer() {
    let restore = control(SubmissionKind::ContextRestore, 1);
    for target in [tex::TEXTURE_3D, tex::TEXTURE_2D_ARRAY] {
        let image = volume_image(target, 2, 2, 4, tex::NO_BUFFER);
        let packed = TexImage {
            texture: 12, internalformat: tex::RGBA4, type_: tex::UNSIGNED_SHORT_4_4_4_4,
            ..volume_image(target, 1, 1, 1, tex::NO_BUFFER)
        };
        let storage =
            kgpu_stream::TexStorage { texture: 10, target, levels: 2, internalformat: tex::RGBA8, width: 4, height: 2, depth: 4 };
        let layer = kgpu_stream::FramebufferAttachLayer {
            framebuffer: 9, attachment: fb::COLOR_ATTACHMENT0, texture: 12, level: 0, layer: 0,
        };
        let mut frozen = frozen_with(&[
            Command::TextureCreate { texture: 9, target },
            Command::TexImage(TexImage { texture: 9, ..image }),
            Command::GenerateMipmap { texture: 9 },
            Command::TextureCreate { texture: 10, target },
            Command::TexStorage(storage),
            // A layer of 4-4-4-4 texels is the source of a copy.
            Command::TextureCreate { texture: 12, target },
            Command::TexImage(packed),
            Command::FramebufferCreate { framebuffer: 9 },
            Command::FramebufferAttachLayer(layer),
            Command::FramebufferBind { framebuffer: 9 },
            texture_2d(11),
            Command::TextureCopy(copied(11)),
        ]);
        // The depth of a 3D image halves with each level, and each level
        // of a 2D array has every layer. Each layer is one read, and one
        // upload into an image that has no texels yet.
        let layers: i32 = if target == tex::TEXTURE_3D { 2 } else { 4 };
        let mut images: Vec<(u32, i32, [i32; 3], u32)> = vec![(9, 0, [2, 2, 4], 16), (9, 1, [1, 1, layers], 4)];
        if target == tex::TEXTURE_3D {
            images.push((9, 2, [1, 1, 1], 4));
        }
        images.extend([(10, 0, [4, 2, 4], 32), (10, 1, [2, 1, layers], 8), (12, 0, [1, 1, 1], 2)]);
        let each_layer: Vec<(u32, i32, i32, [i32; 2], u32)> = images
            .iter()
            .flat_map(|&(texture, level, [width, height, depth], bytes)| {
                (0..depth).map(move |layer| (texture, level, layer, [width, height], bytes))
            })
            .collect();
        let read = |call: &Call| match *call {
            Call::TextureRead { texture, face, level, layer, width, height, texels: (format, type_), .. } => {
                let bytes = width * height * tex::bytes_per_pixel(format, type_).unwrap();
                (face == target).then_some((texture, level, layer, [width, height].map(|side| side as i32), bytes))
            }
            _ => None,
        };
        let empty = |exec: &Executor<RecordingBackend>| -> Vec<(u32, i32, [i32; 3])> {
            let image = |call: &Call| match call {
                Call::TexImage3d { image: i, src: None, .. } => Some((i.texture, i.level, [i.width, i.height, i.depth])),
                _ => None,
            };
            exec.backend().calls.iter().filter_map(image).collect()
        };
        let uploaded = |exec: &Executor<RecordingBackend>| -> Vec<(u32, i32, i32, [i32; 2], u32)> {
            let layer = |call: &Call| match call {
                Call::TexSubImage3d { image: i, src, .. } if i.depth == 1 => {
                    Some((i.texture, i.level, i.z, [i.width, i.height], src[0].len))
                }
                _ => None,
            };
            exec.backend().calls.iter().filter_map(layer).collect()
        };
        // Texture 10 has a storage, which makes its images.
        let without_storage: Vec<(u32, i32, [i32; 3])> =
            images.iter().filter(|image| image.0 != 10).map(|&(texture, level, size, _)| (texture, level, size)).collect();
        let mut exec = restored_from(&mut frozen);
        let reads: Vec<(u32, i32, i32, [i32; 2], u32)> = frozen.backend().calls.iter().filter_map(read).collect();
        assert_eq!(reads, each_layer, "{target:#x}");
        assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)), "{target:#x}");
        assert_eq!(empty(&exec), without_storage, "{target:#x}");
        assert_eq!(uploaded(&exec), each_layer, "{target:#x}");
        assert!(exec.backend().calls.contains(&Call::TexStorage { context: 1, storage }), "{target:#x}");
        let copy = (11, tex::RGBA, tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4, 2);
        assert!(written(&exec).contains(&copy), "{target:#x}");
        // The next checkpoint carries them again.
        let mut again = restored_from(&mut exec);
        assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)), "{target:#x}");
        assert_eq!(uploaded(&again), each_layer, "{target:#x}");
    }
}

#[test]
fn a_restored_context_gets_the_draw_and_read_buffers_of_its_framebuffer_objects() {
    let buffers = |framebuffer, draw, read| Command::FramebufferBuffers { framebuffer, draw, read };
    let mut frozen = frozen_with(&[
        Command::FramebufferCreate { framebuffer: 9 },
        buffers(9, 0b0001, fb::READ_NONE),
        buffers(9, 0b0101, fb::COLOR_ATTACHMENT0 + 2),
        // A new object with the name of a deleted one has the buffers of a
        // new object.
        Command::FramebufferCreate { framebuffer: 10 },
        buffers(10, 0b0010, fb::READ_NONE),
        Command::FramebufferDestroy { framebuffer: 10 },
        Command::FramebufferCreate { framebuffer: 10 },
    ]);
    let restore = control(SubmissionKind::ContextRestore, 1);
    let set = |exec: &Executor<RecordingBackend>| -> Vec<Call> {
        exec.backend().calls.iter().filter(|call| matches!(call, Call::FramebufferBuffers { .. })).cloned().collect()
    };
    let state = [Call::FramebufferBuffers { context: 1, framebuffer: 9, draw: 0b0101, read: fb::COLOR_ATTACHMENT0 + 2 }];
    let mut exec = restored_from(&mut frozen);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(set(&exec), state);
    // The next checkpoint carries them again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(set(&again), state);
}

#[test]
fn a_restored_context_gets_its_renderbuffers_with_their_color() {
    let mut frozen = frozen_with(&[
        rb_create(9),
        rb_storage(9, fb::RGB565, 4, 2),
        // A storage of no pixels has nothing to read.
        rb_create(10),
        rb_storage(10, fb::RGBA8, 0, 4),
    ]);
    let restore = control(SubmissionKind::ContextRestore, 1);
    let ready = Some(completion(CompletionKind::ContextReady, 1, 0, 0));
    // The pixels come through framebuffer objects 1 and 2, which the
    // context does not have.
    let made = |exec: &Executor<RecordingBackend>| -> Vec<Call> {
        let renderbuffer = |call: &&Call| match call {
            Call::RenderbufferStorage { .. } => true,
            Call::BlitFramebuffer { blit, .. } => blit.draw != 0,
            _ => false,
        };
        exec.backend().calls.iter().filter(renderbuffer).cloned().collect()
    };
    let blit = kgpu_stream::BlitFramebuffer {
        read: 1, draw: 2, src: [0, 0, 4, 2], dst: [0, 0, 4, 2], mask: CLEAR_COLOR_BIT, filter: tex::NEAREST,
        resolve: kgpu_stream::BlitResolve::default(),
    };
    let state = [
        Call::RenderbufferStorage { context: 1, renderbuffer: 9, internalformat: fb::RGB565, width: 4, height: 2 },
        Call::BlitFramebuffer { context: 1, blit },
        Call::RenderbufferStorage { context: 1, renderbuffer: 10, internalformat: fb::RGBA8, width: 0, height: 4 },
    ];
    let mut exec = restored_from(&mut frozen);
    let read =
        Call::RenderbufferRead { context: 1, renderbuffer: 9, width: 4, height: 2, internalformat: fb::RGB565, samples: 0 };
    assert_eq!(frozen.backend().calls.iter().filter(|call| matches!(call, Call::RenderbufferRead { .. })).count(), 1);
    assert!(frozen.backend().calls.contains(&read));
    assert_eq!(exec.handle_record(&restore, &[]), ready);
    assert_eq!(made(&exec), state);
    // The next checkpoint carries them again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), ready);
    assert_eq!(made(&again), state);
    // A storage that no checkpoint writes loses its context while its
    // renderbuffer has it.
    let floats = kgpu_stream::RenderbufferStorageMultisample {
        renderbuffer: 9, samples: 4, internalformat: fb::RGBA16F, width: 4, height: 4,
    };
    let unwritten = [rb_create(9), Command::RenderbufferStorageMultisample(floats)];
    let mut exec = restored_from(&mut frozen_with(&unwritten));
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextLost, 1, 0, EIO)));
    for after in [rb_storage(9, fb::RGBA4, 4, 4), Command::RenderbufferDestroy { renderbuffer: 9 }] {
        let mut exec = restored_from(&mut frozen_with(&[unwritten[0], unwritten[1], after]));
        assert_eq!(exec.handle_record(&restore, &[]), ready, "{after:?}");
    }
}

#[test]
fn a_restored_context_gets_its_renderbuffers_with_their_depth_and_stencil() {
    let restore = control(SubmissionKind::ContextRestore, 1);
    let ready = Some(completion(CompletionKind::ContextReady, 1, 0, 0));
    for (internalformat, format, type_, texel, mask) in [
        (fb::DEPTH_COMPONENT16, tex::DEPTH_COMPONENT, tex::UNSIGNED_SHORT, 2, CLEAR_DEPTH_BIT),
        (tex::DEPTH_COMPONENT24, tex::DEPTH_COMPONENT, tex::UNSIGNED_INT, 4, CLEAR_DEPTH_BIT),
        (tex::DEPTH_COMPONENT32F, tex::DEPTH_COMPONENT, tex::FLOAT, 4, CLEAR_DEPTH_BIT),
        (tex::DEPTH24_STENCIL8, tex::DEPTH_STENCIL, tex::UNSIGNED_INT_24_8, 4, CLEAR_DEPTH_BIT | CLEAR_STENCIL_BIT),
        (
            tex::DEPTH32F_STENCIL8,
            tex::DEPTH_STENCIL,
            tex::FLOAT_32_UNSIGNED_INT_24_8_REV,
            8,
            CLEAR_DEPTH_BIT | CLEAR_STENCIL_BIT,
        ),
    ] {
        let mut frozen = frozen_with(&[rb_create(9), rb_storage(9, internalformat, 4, 2)]);
        let mut exec = restored_from(&mut frozen);
        let read = Call::RenderbufferDepthRead {
            context: 1, renderbuffer: 9, width: 4, height: 2, internalformat, samples: 0, texels: (format, type_),
        };
        assert!(frozen.backend().calls.contains(&read), "{internalformat:#x}");
        assert_eq!(exec.handle_record(&restore, &[]), ready, "{internalformat:#x}");
        // The texels come through texture 1, which the context does not
        // have, in the format of the renderbuffer, and through framebuffer
        // objects 1 and 2.
        let calls = &exec.backend().calls;
        let uploaded = calls.iter().any(|call| match call {
            Call::TextureImage { image, src, .. } => {
                (image.texture, image.internalformat, image.format, image.type_) == (1, internalformat, format, type_)
                    && src.as_ref().is_some_and(|src| src.iter().map(|extent| extent.len).sum::<u32>() == 4 * 2 * texel)
            }
            Call::DepthStencilSubImage { .. } => type_ == tex::FLOAT_32_UNSIGNED_INT_24_8_REV,
            _ => false,
        });
        assert!(uploaded, "{internalformat:#x}");
        let points = |framebuffer, kind, name| {
            let attached = calls.iter().filter_map(move |call| match call {
                Call::FramebufferAttach { attach, .. }
                    if (attach.framebuffer, attach.kind, attach.name) == (framebuffer, kind, name) =>
                {
                    Some(attach.attachment)
                }
                _ => None,
            });
            // The color of the pbuffer came through the same names.
            attached.fold(0, |mask, attachment| match attachment {
                fb::DEPTH_ATTACHMENT => mask | CLEAR_DEPTH_BIT,
                fb::STENCIL_ATTACHMENT => mask | CLEAR_STENCIL_BIT,
                _ => mask,
            })
        };
        assert_eq!(points(1, fb::TEXTURE, 1), mask, "{internalformat:#x}");
        assert_eq!(points(2, fb::RENDERBUFFER, 9), mask, "{internalformat:#x}");
        let blit = kgpu_stream::BlitFramebuffer {
            read: 1, draw: 2, src: [0, 0, 4, 2], dst: [0, 0, 4, 2], mask, filter: tex::NEAREST,
            resolve: kgpu_stream::BlitResolve::default(),
        };
        assert!(calls.contains(&Call::BlitFramebuffer { context: 1, blit }), "{internalformat:#x}");
    }
    // No texture has stencil alone, so no blit brings the pixels of a
    // renderbuffer of it: each gets its texel through framebuffer object 2.
    let internalformat = fb::STENCIL_INDEX8;
    let mut frozen = frozen_with(&[rb_create(9), rb_storage(9, internalformat, 4, 2)]);
    let mut exec = restored_from(&mut frozen);
    let read = Call::RenderbufferDepthRead {
        context: 1, renderbuffer: 9, width: 4, height: 2, internalformat, samples: 0,
        texels: (tex::STENCIL_INDEX, tex::UNSIGNED_BYTE),
    };
    assert!(frozen.backend().calls.contains(&read));
    assert_eq!(exec.handle_record(&restore, &[]), ready);
    let calls = &exec.backend().calls;
    let attached: Vec<u32> = calls
        .iter()
        .filter_map(|call| match call {
            Call::FramebufferAttach { attach, .. } if attach.name == 9 => Some(attach.attachment),
            _ => None,
        })
        .collect();
    assert_eq!(attached, [fb::STENCIL_ATTACHMENT]);
    let written = Call::FramebufferDepthStencil {
        context: 1, framebuffer: 2, rect: [0, 0, 4, 2], depth: None, stencil: Some(vec![0; 8]),
    };
    assert!(calls.contains(&written));
    assert!(!calls.iter().any(|call| matches!(call, Call::BlitFramebuffer { blit, .. } if blit.draw == 2)));
}

#[test]
fn a_restored_context_gets_its_depth_textures_with_their_depth_and_stencil() {
    let restore = control(SubmissionKind::ContextRestore, 1);
    let ready = Some(completion(CompletionKind::ContextReady, 1, 0, 0));
    for (internalformat, format, type_, texel) in [
        (fb::DEPTH_COMPONENT16, tex::DEPTH_COMPONENT, tex::UNSIGNED_SHORT, 2),
        (tex::DEPTH_COMPONENT24, tex::DEPTH_COMPONENT, tex::UNSIGNED_INT, 4),
        (tex::DEPTH_COMPONENT32F, tex::DEPTH_COMPONENT, tex::FLOAT, 4),
        (tex::DEPTH24_STENCIL8, tex::DEPTH_STENCIL, tex::UNSIGNED_INT_24_8, 4),
        (tex::DEPTH32F_STENCIL8, tex::DEPTH_STENCIL, tex::FLOAT_32_UNSIGNED_INT_24_8_REV, 8),
    ] {
        let image = tex_image(9, tex::TEXTURE_2D, internalformat, format, type_, tex::NO_BUFFER);
        let mut frozen = frozen_with(&[
            texture_2d(9),
            Command::TexImage(image),
            texture_2d(10),
            Command::TexStorage(storage_2d(10, 1, internalformat, 2)),
        ]);
        let read = |texture| Call::TextureDepthRead {
            context: 1, texture, face: tex::TEXTURE_2D, level: 0, width: 2, height: 2, internalformat,
            texels: (format, type_),
        };
        let mut exec = restored_from(&mut frozen);
        assert!([9, 10].iter().all(|&texture| frozen.backend().calls.contains(&read(texture))), "{internalformat:#x}");
        assert_eq!(exec.handle_record(&restore, &[]), ready, "{internalformat:#x}");
        let uploaded = exec.backend().calls.iter().any(|call| match call {
            Call::TextureImage { image, src: Some(src), .. } => {
                (image.texture, image.internalformat, image.format, image.type_) == (9, internalformat, format, type_)
                    && src.iter().map(|extent| extent.len).sum::<u32>() == 2 * 2 * texel
            }
            Call::DepthStencilSubImage { .. } => type_ == tex::FLOAT_32_UNSIGNED_INT_24_8_REV,
            _ => false,
        });
        assert!(uploaded, "{internalformat:#x}");
        assert!(exec.backend().calls.contains(&Call::TexStorage { context: 1, storage: storage_2d(10, 1, internalformat, 2) }));
        // The next checkpoint carries them again.
        let mut again = restored_from(&mut exec);
        assert!([9, 10].iter().all(|&texture| exec.backend().calls.contains(&read(texture))), "{internalformat:#x}");
        assert_eq!(again.handle_record(&restore, &[]), ready, "{internalformat:#x}");
    }
}

/// A renderbuffer of each `(internalformat, format, type, bytes of a
/// texel)` comes back from texels of the format and the type, through two
/// checkpoints.
fn renderbuffers_come_back_from_texels(storages: &[(u32, u32, u32, u32)]) {
    let restore = control(SubmissionKind::ContextRestore, 1);
    let ready = Some(completion(CompletionKind::ContextReady, 1, 0, 0));
    for &(internalformat, format, type_, texel) in storages {
        let mut frozen = frozen_with(&[rb_create(9), rb_storage(9, internalformat, 4, 2)]);
        let mut exec = restored_from(&mut frozen);
        let read = Call::RenderbufferTexelRead { context: 1, renderbuffer: 9, width: 4, height: 2, texels: (format, type_) };
        assert!(frozen.backend().calls.contains(&read), "{internalformat:#x}");
        assert_eq!(exec.handle_record(&restore, &[]), ready, "{internalformat:#x}");
        // The texels come through texture 1, which the context does not
        // have, in the format of the renderbuffer.
        let calls = &exec.backend().calls;
        let uploaded = calls.iter().any(|call| match call {
            Call::TextureImage { image, src: Some(src), .. } => {
                (image.texture, image.internalformat, image.format, image.type_) == (1, internalformat, format, type_)
                    && src.iter().map(|extent| extent.len).sum::<u32>() == 4 * 2 * texel
            }
            _ => false,
        });
        assert!(uploaded, "{internalformat:#x}");
        let blit = kgpu_stream::BlitFramebuffer {
            read: 1, draw: 2, src: [0, 0, 4, 2], dst: [0, 0, 4, 2], mask: CLEAR_COLOR_BIT, filter: tex::NEAREST,
            resolve: kgpu_stream::BlitResolve::default(),
        };
        assert!(calls.contains(&Call::BlitFramebuffer { context: 1, blit }), "{internalformat:#x}");
        // The next checkpoint carries it again.
        let mut again = restored_from(&mut exec);
        assert_eq!(again.handle_record(&restore, &[]), ready, "{internalformat:#x}");
    }
}

/// No record gives texels of `internalformat` to the samples of a
/// multisampled storage, so its context is lost.
fn multisampled_renderbuffer_loses_its_context(internalformat: u32) {
    let restore = control(SubmissionKind::ContextRestore, 1);
    let multisampled = Command::RenderbufferStorageMultisample(kgpu_stream::RenderbufferStorageMultisample {
        renderbuffer: 9, samples: 4, internalformat, width: 4, height: 2,
    });
    let mut exec = restored_from(&mut frozen_with(&[rb_create(9), multisampled]));
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextLost, 1, 0, EIO)));
}

#[test]
fn a_restored_context_gets_its_renderbuffers_of_floats() {
    renderbuffers_come_back_from_texels(&[
        (fb::R16F, tex::RED, tex::HALF_FLOAT, 2),
        (fb::RG16F, tex::RG, tex::HALF_FLOAT, 4),
        (fb::RGBA16F, tex::RGBA, tex::HALF_FLOAT, 8),
        (tex::R32F, tex::RED, tex::FLOAT, 4),
        (tex::RG32F, tex::RG, tex::FLOAT, 8),
        (tex::RGBA32F, tex::RGBA, tex::FLOAT, 16),
        (tex::R11F_G11F_B10F, tex::RGB, tex::HALF_FLOAT, 6),
    ]);
    multisampled_renderbuffer_loses_its_context(fb::RGBA16F);
}

#[test]
fn a_restored_context_gets_its_renderbuffers_of_integers_of_ten_bits_and_of_srgb() {
    let integers: Vec<(u32, u32, u32, u32)> =
        tex::SIZED_PAIRS.iter().copied().filter(|pair| fb::is_integer(pair.0) && pair.1 != tex::RGB_INTEGER).collect();
    assert_eq!(integers.len(), 19);
    renderbuffers_come_back_from_texels(&integers);
    renderbuffers_come_back_from_texels(&[
        (tex::RGB10_A2, tex::RGBA, tex::UNSIGNED_INT_2_10_10_10_REV, 4),
        (tex::SRGB8_ALPHA8, tex::RGBA, tex::UNSIGNED_BYTE, 4),
    ]);
    multisampled_renderbuffer_loses_its_context(tex::RGB10_A2);
    multisampled_renderbuffer_loses_its_context(tex::SRGB8_ALPHA8);
}

/// `call` with its texels at the start of the snapshot bytes: where they
/// lie is different in each checkpoint.
fn anywhere(call: Call) -> Call {
    match call {
        Call::FramebufferColor { context, framebuffer, size, src } => {
            let src = src.into_iter().map(|extent| ext(0, extent.len)).collect();
            Call::FramebufferColor { context, framebuffer, size, src }
        }
        other => other,
    }
}

#[test]
fn a_restored_context_gets_its_multisampled_renderbuffers_with_a_texel_for_each_pixel() {
    let restore = control(SubmissionKind::ContextRestore, 1);
    let ready = Some(completion(CompletionKind::ContextReady, 1, 0, 0));
    for (internalformat, format, type_) in [
        (fb::RGB565, tex::RGBA, tex::UNSIGNED_BYTE),
        (fb::DEPTH_COMPONENT16, tex::DEPTH_COMPONENT, tex::UNSIGNED_SHORT),
        (tex::DEPTH24_STENCIL8, tex::DEPTH_STENCIL, tex::UNSIGNED_INT_24_8),
        (fb::STENCIL_INDEX8, tex::STENCIL_INDEX, tex::UNSIGNED_BYTE),
    ] {
        let storage =
            kgpu_stream::RenderbufferStorageMultisample { renderbuffer: 9, samples: 4, internalformat, width: 4, height: 2 };
        let mut frozen = frozen_with(&[rb_create(9), Command::RenderbufferStorageMultisample(storage)]);
        let mut exec = restored_from(&mut frozen);
        // A checkpoint keeps the resolve of the samples of each pixel.
        let read = match format {
            tex::RGBA => Call::RenderbufferRead { context: 1, renderbuffer: 9, width: 4, height: 2, internalformat, samples: 4 },
            _ => Call::RenderbufferDepthRead {
                context: 1, renderbuffer: 9, width: 4, height: 2, internalformat, samples: 4, texels: (format, type_),
            },
        };
        assert!(frozen.backend().calls.contains(&read), "{internalformat:#x}");
        assert_eq!(exec.handle_record(&restore, &[]), ready, "{internalformat:#x}");
        // Each sample of a pixel gets that texel, through framebuffer
        // object 2, which the context does not have: object 1 carried the
        // color of the pbuffer.
        let made = |exec: &Executor<RecordingBackend>| -> Vec<Call> {
            let texels = |call: &&Call| match call {
                Call::RenderbufferStorageMultisample { .. } | Call::FramebufferColor { .. } => true,
                Call::FramebufferDepthStencil { .. } => true,
                Call::FramebufferAttach { attach, .. } => attach.name == 9,
                Call::BlitFramebuffer { blit, .. } => blit.draw != 0,
                _ => false,
            };
            exec.backend().calls.iter().filter(texels).cloned().map(anywhere).collect()
        };
        let state = made(&exec);
        assert_eq!(state[0], Call::RenderbufferStorageMultisample { context: 1, storage }, "{internalformat:#x}");
        let points: Vec<u32> = state[1..state.len() - 1]
            .iter()
            .map(|call| match call {
                Call::FramebufferAttach { attach, .. } if (attach.framebuffer, attach.kind) == (2, fb::RENDERBUFFER) => {
                    attach.attachment
                }
                other => panic!("{other:?}"),
            })
            .collect();
        let written = match (format, state.last()) {
            (tex::RGBA, Some(Call::FramebufferColor { context: 1, framebuffer: 2, size: [4, 2], src })) => {
                assert_eq!(points, [fb::COLOR_ATTACHMENT0]);
                src.iter().map(|extent| extent.len).sum::<u32>() == 32
            }
            (tex::DEPTH_COMPONENT, Some(Call::FramebufferDepthStencil { framebuffer: 2, rect, depth, stencil, .. })) => {
                assert_eq!(points, [fb::DEPTH_ATTACHMENT]);
                (*rect, depth, stencil) == ([0, 0, 4, 2], &Some(vec![0.0; 8]), &None)
            }
            (tex::STENCIL_INDEX, Some(Call::FramebufferDepthStencil { framebuffer: 2, rect, depth, stencil, .. })) => {
                assert_eq!(points, [fb::STENCIL_ATTACHMENT]);
                (*rect, depth, stencil) == ([0, 0, 4, 2], &None, &Some(vec![0; 8]))
            }
            (_, Some(Call::FramebufferDepthStencil { framebuffer: 2, rect, depth, stencil, .. })) => {
                assert_eq!(points, [fb::DEPTH_ATTACHMENT, fb::STENCIL_ATTACHMENT]);
                (*rect, depth, stencil) == ([0, 0, 4, 2], &Some(vec![0.0; 8]), &Some(vec![0; 8]))
            }
            _ => false,
        };
        assert!(written, "{internalformat:#x} {state:?}");
        // The next checkpoint carries it again.
        let mut again = restored_from(&mut exec);
        assert_eq!(again.handle_record(&restore, &[]), ready, "{internalformat:#x}");
        assert_eq!(made(&again), state, "{internalformat:#x}");
    }
    // A multisampled renderbuffer gets its texels through one framebuffer
    // object, beside the one that carries the color of the pbuffer, and
    // the table has room for one more only.
    let color = kgpu_stream::RenderbufferStorageMultisample {
        renderbuffer: 9, samples: 4, internalformat: fb::RGBA8, width: 4, height: 2,
    };
    let mut full: Vec<Command> = (1..MAX_FRAMEBUFFERS_PER_CONTEXT as u32)
        .filter(|&name| name != 7)
        .map(|framebuffer| Command::FramebufferCreate { framebuffer })
        .collect();
    let mut exec = restored_from(&mut frozen_with(&full));
    assert_eq!(exec.handle_record(&restore, &[]), ready);
    full.extend([rb_create(9), Command::RenderbufferStorageMultisample(color)]);
    let mut exec = restored_from(&mut frozen_with(&full));
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextLost, 1, 0, EIO)));
}

#[test]
fn a_restored_context_gets_its_multisampled_windows_with_a_texel_for_each_pixel() {
    let restore = control(SubmissionKind::ContextRestore, 1);
    let ready = Some(completion(CompletionKind::ContextReady, 1, 0, 0));
    let mut frozen = frozen_with(&[
        Command::SurfaceBo { surface: 9, anchor: 1, depth_bits: 24, stencil_bits: 8, samples: 4 },
        Command::SurfaceColor { surface: 9, buffer: 2 },
        // A window with no color buffer is one after a swap, whose samples
        // are undefined.
        Command::SurfaceBo { surface: 10, anchor: 1, depth_bits: 24, stencil_bits: 8, samples: 4 },
    ]);
    let mut exec = restored_from(&mut frozen);
    let reads: Vec<&Call> = frozen
        .backend()
        .calls
        .iter()
        .filter(|call| matches!(call, Call::SurfaceDepthRead { .. } | Call::SurfaceSamplesRead { .. }))
        .collect();
    assert_eq!(reads, [
        &Call::SurfaceDepthRead {
            context: 1, surface: 9, width: 4, height: 4, internalformat: tex::DEPTH24_STENCIL8, samples: 4,
            texels: (tex::DEPTH_STENCIL, tex::UNSIGNED_INT_24_8),
        },
        &Call::SurfaceSamplesRead { context: 1, surface: 9, width: 4, height: 4 },
    ]);
    assert_eq!(exec.handle_record(&restore, &[]), ready);
    let made = |exec: &Executor<RecordingBackend>| -> Vec<Call> {
        let window = |call: &&Call| match call {
            Call::SurfaceBo { surface: 9 | 10, .. } | Call::BindSurface { surface: 9 | 10, .. } => true,
            Call::FramebufferColor { .. } | Call::FramebufferDepthStencil { .. } => true,
            _ => false,
        };
        exec.backend().calls.iter().filter(window).cloned().map(anywhere).collect()
    };
    // The texels go to the samples of the window while it is bound, and
    // its color BO stays as the last resolve left it.
    let state = made(&exec);
    assert!(matches!(state[0], Call::SurfaceBo { surface: 9, anchor: 3, depth_bits: 24, stencil_bits: 8, samples: 4, .. }));
    assert_eq!(state[1], Call::BindSurface { context: 1, surface: 9 });
    assert!(matches!(&state[2], Call::FramebufferColor { context: 1, framebuffer: 0, size: [4, 4], src } if src[0].len == 64));
    let depth = Call::FramebufferDepthStencil {
        context: 1, framebuffer: 0, rect: [0, 0, 4, 4], depth: Some(vec![0.0; 16]), stencil: Some(vec![0; 16]),
    };
    assert_eq!(state[3], depth);
    assert!(matches!(state[4], Call::SurfaceBo { surface: 10, samples: 4, .. }));
    assert_eq!(state.len(), 5);
    assert!(!exec.backend().calls.iter().any(|call| matches!(call, Call::SurfaceResolve { .. })));
    // The next checkpoint carries them again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), ready);
    assert_eq!(made(&again), state);
}

#[test]
fn a_restored_context_gets_its_surfaces_with_their_depth_and_stencil() {
    let restore = control(SubmissionKind::ContextRestore, 1);
    let ready = Some(completion(CompletionKind::ContextReady, 1, 0, 0));
    let mut frozen = frozen_with(&[
        Command::SurfaceCreate { surface: 8, width: 4, height: 2, depth_bits: 24, stencil_bits: 0, format: 0 },
        Command::SurfaceBo { surface: 9, anchor: 1, depth_bits: 24, stencil_bits: 8, samples: 0 },
        Command::SurfaceColor { surface: 9, buffer: 2 },
        // A window with no color buffer is one after a swap, whose depth
        // and stencil are undefined.
        Command::SurfaceBo { surface: 10, anchor: 1, depth_bits: 24, stencil_bits: 8, samples: 0 },
    ]);
    let made = |exec: &Executor<RecordingBackend>| -> Vec<Call> {
        let surface = |call: &&Call| match call {
            Call::CreateSurface { surface: 8, .. } | Call::SurfaceBo { surface: 9, .. } => true,
            Call::BindSurface { surface: 8 | 9, .. } => true,
            Call::TextureImage { image, .. } => image.format != tex::RGBA,
            Call::BlitFramebuffer { blit, .. } => blit.mask != CLEAR_COLOR_BIT,
            _ => false,
        };
        exec.backend().calls.iter().filter(surface).cloned().collect()
    };
    // The texels of each surface come through texture 1 and framebuffer
    // object 1, which the context does not have, while the surface is
    // bound. The window has the size of its anchor.
    let upload_image = |internalformat, (format, type_): (u32, u32), height| TextureImage {
        texture: 1, face: tex::TEXTURE_2D, level: 0, internalformat, width: 4, height, format, type_, buffer: 0,
        buffer_offset: 0,
    };
    let blit = |height, mask| Call::BlitFramebuffer {
        context: 1,
        blit: kgpu_stream::BlitFramebuffer {
            read: 1, draw: 0, src: [0, 0, 4, height], dst: [0, 0, 4, height], mask, filter: tex::NEAREST,
            resolve: kgpu_stream::BlitResolve::default(),
        },
    };
    let mut exec = restored_from(&mut frozen);
    let reads: Vec<&Call> =
        frozen.backend().calls.iter().filter(|call| matches!(call, Call::SurfaceDepthRead { .. })).collect();
    let (depth, both) = ((tex::DEPTH_COMPONENT, tex::UNSIGNED_INT), (tex::DEPTH_STENCIL, tex::UNSIGNED_INT_24_8));
    assert_eq!(reads, [
        &Call::SurfaceDepthRead {
            context: 1, surface: 8, width: 4, height: 2, internalformat: tex::DEPTH_COMPONENT24, samples: 0,
            texels: depth,
        },
        &Call::SurfaceDepthRead {
            context: 1, surface: 9, width: 4, height: 4, internalformat: tex::DEPTH24_STENCIL8, samples: 0,
            texels: both,
        },
    ]);
    assert_eq!(exec.handle_record(&restore, &[]), ready);
    let state = made(&exec);
    let made_at = |surface| {
        let makes = |call: &Call| {
            matches!(call, Call::CreateSurface { surface: s, .. } | Call::SurfaceBo { surface: s, .. } if *s == surface)
        };
        state.iter().position(makes).unwrap()
    };
    let (pbuffer, window) = (made_at(8), made_at(9));
    assert!(matches!(state[pbuffer], Call::CreateSurface { depth_bits: 24, stencil_bits: 0, width: 4, height: 2, .. }));
    assert_eq!(state[pbuffer + 1], Call::BindSurface { context: 1, surface: 8 });
    let uploads = |call: &Call, image: TextureImage, bytes| {
        matches!(call, Call::TextureImage { image: made, src: Some(src), .. }
            if *made == TextureImage { buffer: made.buffer, ..image } && src[0].len == bytes)
    };
    assert!(uploads(&state[pbuffer + 2], upload_image(tex::DEPTH_COMPONENT24, depth, 2), 32));
    assert_eq!(state[pbuffer + 3], blit(2, CLEAR_DEPTH_BIT));
    assert!(matches!(state[window], Call::SurfaceBo { anchor: 3, depth_bits: 24, stencil_bits: 8, .. }));
    assert_eq!(state[window + 1], Call::BindSurface { context: 1, surface: 9 });
    assert!(uploads(&state[window + 2], upload_image(tex::DEPTH24_STENCIL8, both, 4), 64));
    assert_eq!(state[window + 3], blit(4, CLEAR_DEPTH_BIT | CLEAR_STENCIL_BIT));
    // The next checkpoint carries them again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), ready);
    assert_eq!(made(&again).len(), state.len());
}

#[test]
fn a_restored_context_gets_the_faces_of_its_cube_maps() {
    let (first, last) = (tex::CUBE_MAP_POSITIVE_X, tex::CUBE_MAP_NEGATIVE_Z);
    let face = |face, level, size, buffer| TextureImage {
        level,
        internalformat: tex::RGBA,
        format: tex::RGBA,
        ..image(9, face, size, size, buffer)
    };
    let storage = kgpu_stream::TexStorage { target: tex::TEXTURE_CUBE_MAP, ..storage_2d(10, 1, tex::RGBA8, 1) };
    let mut frozen = frozen_with(&[
        // The renderer makes the smaller images of each face.
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_CUBE_MAP },
        Command::TextureImage(face(first, 0, 2, tex::NO_BUFFER)),
        Command::TextureImage(face(last, 0, 2, tex::NO_BUFFER)),
        Command::GenerateMipmap { texture: 9 },
        // A storage has an image of each face.
        Command::TextureCreate { texture: 10, target: tex::TEXTURE_CUBE_MAP },
        Command::TexStorage(storage),
        Command::TextureBind { unit: 0, target: tex::TEXTURE_CUBE_MAP, texture: 9 },
    ]);
    let restore = control(SubmissionKind::ContextRestore, 1);
    let create = |texture| Call::CreateTexture { context: 1, texture, target: tex::TEXTURE_CUBE_MAP };
    let made = |of, level, size: i32, buffer, at| Call::TextureImage {
        context: 1,
        image: face(of, level, size, buffer),
        src: Some(vec![ext(at, (size * size * 4) as u32)]),
    };
    let mut state = vec![
        create(9),
        made(first, 0, 2, 3, 0),
        made(first, 1, 1, 4, 16),
        made(last, 0, 2, 5, 20),
        made(last, 1, 1, 6, 36),
        create(10),
        Call::TexStorage { context: 1, storage },
    ];
    state.extend((first..=last).zip(0..).map(|(face, nth)| Call::TextureSubImage {
        context: 1,
        image: TextureSubImage {
            texture: 10, face, level: 0, x: 0, y: 0, width: 1, height: 1, format: tex::RGBA,
            type_: tex::UNSIGNED_BYTE, buffer: 7 + nth, buffer_offset: 0,
        },
        src: vec![ext(40 + 4 * u64::from(nth), 4)],
    }));
    state.push(Call::TextureBind { context: 1, unit: 0, target: tex::TEXTURE_CUBE_MAP, texture: 9 });
    let mut exec = restored_from(&mut frozen);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(textures_made(&exec), state);
    // The next checkpoint carries them again.
    let mut again = restored_from(&mut exec);
    assert_eq!(again.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(textures_made(&again), state);
}

#[test]
fn a_texture_that_no_checkpoint_writes_loses_its_context_while_it_lives() {
    let lost = Some(completion(CompletionKind::ContextLost, 1, 0, EIO));
    let ready = Some(completion(CompletionKind::ContextReady, 1, 0, 0));
    let restore = control(SubmissionKind::ContextRestore, 1);
    let floats = tex_image(9, tex::TEXTURE_2D, tex::RGB16F, tex::RGB, tex::HALF_FLOAT, tex::NO_BUFFER);
    let storage = storage_2d(9, 1, tex::RGB16F, 1);
    // No framebuffer object of the renderer takes an image of integers of
    // red, green and blue, or of `SRGB8`.
    let integers = tex_image(9, tex::TEXTURE_2D, tex::RGB8UI, tex::RGB_INTEGER, tex::UNSIGNED_BYTE, tex::NO_BUFFER);
    let srgb = tex_image(9, tex::TEXTURE_2D, tex::SRGB8, tex::RGB, tex::UNSIGNED_BYTE, tex::NO_BUFFER);
    for unwritten in [
        Command::TexImage(floats),
        Command::TexStorage(storage),
        Command::TexImage(integers),
        Command::TexImage(srgb),
        Command::GenerateMipmap { texture: 9 },
    ] {
        let mut exec = restored_from(&mut frozen_with(&[texture_2d(9), unwritten]));
        assert_eq!(exec.handle_record(&restore, &[]), lost, "{unwritten:?}");
        // A later image of RGBA bytes does not make the texture one that a
        // checkpoint writes, and its end does.
        let mut exec = restored_from(&mut frozen_with(&[texture_2d(9), unwritten, rgba(9, 0, 1, 1)]));
        assert_eq!(exec.handle_record(&restore, &[]), lost, "{unwritten:?}");
        let gone = [texture_2d(9), unwritten, Command::TextureDestroy { texture: 9 }, texture_2d(9), rgba(9, 0, 1, 1)];
        let mut exec = restored_from(&mut frozen_with(&gone));
        assert_eq!(exec.handle_record(&restore, &[]), ready, "{unwritten:?}");
    }
    // No draw of the renderer samples a layer, so an image of depth or of
    // luminance of a 3D or 2D array texture is not written.
    let depth = tex::DEPTH_COMPONENT16;
    let layered = [
        tex_image(9, tex::TEXTURE_2D_ARRAY, depth, tex::DEPTH_COMPONENT, tex::UNSIGNED_SHORT, tex::NO_BUFFER),
        tex_image(9, tex::TEXTURE_3D, tex::LUMINANCE, tex::LUMINANCE, tex::UNSIGNED_BYTE, tex::NO_BUFFER),
    ];
    for image in layered {
        let made = [Command::TextureCreate { texture: 9, target: image.target }, Command::TexImage(image)];
        let mut exec = restored_from(&mut frozen_with(&made[..1]));
        assert_eq!(exec.handle_record(&restore, &[]), ready, "{image:?}");
        let mut exec = restored_from(&mut frozen_with(&made));
        assert_eq!(exec.handle_record(&restore, &[]), lost, "{image:?}");
    }
    // No copy into an image of RGBA takes the components of half floats.
    let copy = [
        rb_create(8),
        rb_storage(8, fb::RGBA16F, 1, 1),
        Command::FramebufferCreate { framebuffer: 9 },
        attach(9, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, 8, fb::RENDERBUFFER),
        Command::FramebufferBind { framebuffer: 9 },
        texture_2d(9),
        Command::TextureCopy(copied(9)),
    ];
    let mut exec = restored_from(&mut frozen_with(&copy[..6]));
    assert_eq!(exec.handle_record(&restore, &[]), ready);
    let mut exec = restored_from(&mut frozen_with(&copy));
    assert_eq!(exec.handle_record(&restore, &[]), lost);
    // Nor does one take those of an image of `SRGB8_ALPHA8`, which the
    // texels of the image name as bytes.
    let encoded = tex_image(8, tex::TEXTURE_2D, tex::SRGB8_ALPHA8, tex::RGBA, tex::UNSIGNED_BYTE, tex::NO_BUFFER);
    for source in [
        [rb_create(8), rb_storage(8, tex::SRGB8_ALPHA8, 1, 1), attach(9, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, 8, fb::RENDERBUFFER)],
        [texture_2d(8), Command::TexImage(encoded), attach(9, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 8, tex::TEXTURE_2D)],
    ] {
        let [object, pixels, attached] = source;
        let copy = [
            object,
            pixels,
            Command::FramebufferCreate { framebuffer: 9 },
            attached,
            Command::FramebufferBind { framebuffer: 9 },
            texture_2d(9),
            Command::TextureCopy(copied(9)),
        ];
        let mut exec = restored_from(&mut frozen_with(&copy[..6]));
        assert_eq!(exec.handle_record(&restore, &[]), ready, "{object:?}");
        let mut exec = restored_from(&mut frozen_with(&copy));
        assert_eq!(exec.handle_record(&restore, &[]), lost, "{object:?}");
    }
    // Nor does one from a framebuffer object with no read buffer.
    let unread = [
        Command::FramebufferBuffers { framebuffer: 7, draw: 0b0001, read: fb::READ_NONE },
        texture_2d(9),
        Command::TextureCopy(copied(9)),
    ];
    let mut exec = restored_from(&mut frozen_with(&unread[..2]));
    assert_eq!(exec.handle_record(&restore, &[]), ready);
    let mut exec = restored_from(&mut frozen_with(&unread));
    assert_eq!(exec.handle_record(&restore, &[]), lost);
    // The images of its textures are past the budget of one context.
    let levels = tex::MAX_LEVEL_2D + 1;
    let many: Vec<Command> = (1..=8192 / levels as u32 + 1)
        .flat_map(|texture| [texture_2d(texture)].into_iter().chain((0..levels).map(move |level| rgba(texture, level, 1, 1))))
        .collect();
    let mut exec = restored_from(&mut frozen_with(&many));
    assert_eq!(exec.handle_record(&restore, &[]), lost);
    // The texels of its textures are past the budget of one context.
    let large: Vec<Command> = (1..=5).flat_map(|texture| [texture_2d(texture), rgba(texture, 0, 4096, 4096)]).collect();
    let mut exec = restored_from(&mut frozen_with(&large));
    assert_eq!(exec.handle_record(&restore, &[]), lost);
}

#[test]
fn a_context_that_holds_what_no_checkpoint_carries_is_lost_in_the_new_host() {
    let lost = Some(completion(CompletionKind::ContextLost, 1, 0, EIO));
    let restore = control(SubmissionKind::ContextRestore, 1);
    // No checkpoint writes a multisampled storage of floats.
    let floats = kgpu_stream::RenderbufferStorageMultisample {
        renderbuffer: 6, samples: 4, internalformat: fb::RGBA16F, width: 4, height: 4,
    };
    let mut exec = restored_from(&mut frozen_with(&[Command::RenderbufferStorageMultisample(floats)]));
    assert_eq!(exec.handle_record(&restore, &[]), lost);
    assert!(!exec.backend().calls.contains(&Call::CreateContext { context: 1 }));
    // It stays lost until the kernel destroys it.
    let s = clear_again(1);
    assert_eq!(exec.handle_record(&submit_listing(1, 1, &s, &[]), &s), Some(completion(CompletionKind::ContextLost, 1, 1, EIO)));
    // The color of a pbuffer comes back through a framebuffer object, and
    // the table has no room for one more.
    let full: Vec<Command> =
        (1..=MAX_FRAMEBUFFERS_PER_CONTEXT as u32).filter(|&name| name != 7).map(|framebuffer| Command::FramebufferCreate { framebuffer }).collect();
    let mut exec = restored_from(&mut frozen_with(&full));
    assert_eq!(exec.handle_record(&restore, &[]), lost);
    // The stores of its buffers are past the budget of one context.
    let large: Vec<Command> = (1..=5)
        .flat_map(|buffer| [Command::BufferCreate { buffer }, store(buffer, buf::MAX_SIZE, buf::STATIC_DRAW, buf::ARRAY_BUFFER)])
        .collect();
    let mut exec = restored_from(&mut frozen_with(&large));
    assert_eq!(exec.handle_record(&restore, &[]), lost);
    // An object that is gone at the checkpoint holds nothing.
    let gone =
        [Command::TextureCreate { texture: 9, target: tex::TEXTURE_CUBE_MAP }, Command::TextureDestroy { texture: 9 }];
    let mut exec = restored_from(&mut frozen_with(&gone));
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
}

#[test]
fn a_context_of_a_checkpoint_that_is_refused_is_lost_and_no_other() {
    let lost = Some(completion(CompletionKind::ContextLost, 1, 0, EIO));
    let restore = control(SubmissionKind::ContextRestore, 1);
    // No checkpoint, or one that the executor refused.
    let mut exec = recording();
    assert_eq!(exec.handle_record(&restore, &[]), lost);
    // The replay did not make a BO that a stream names.
    let mut frozen = frozen_with(&[]);
    let index = frozen.snapshot().unwrap();
    let mut exec = recording();
    exec.backend_mut().snapshot = frozen.backend().snapshot.clone();
    assert!(exec.restore(&index));
    with_bos(&mut exec, &[3, 4]);
    assert_eq!(exec.handle_record(&restore, &[]), lost);
    assert!(exec.backend().calls.contains(&Call::DestroyContext { context: 1 }));
    // Bytes that are no stream of this executor.
    let mut exec = restored_from(&mut frozen);
    let bytes = exec.backend().snapshot.len();
    exec.backend_mut().snapshot[bytes - 200..].fill(0xff);
    assert_eq!(exec.handle_record(&restore, &[]), lost);
    // A renderer that refuses a call of a stream.
    let mut exec = restored_from(&mut frozen);
    exec.backend_mut().raise_on = Some(|call| matches!(call, Call::SurfaceColor { .. }).then_some(0x0502));
    assert_eq!(exec.handle_record(&restore, &[]), None);
    assert_eq!(exec.take_immediate(), [completion(CompletionKind::ContextLost, 1, 0, EIO)]);
    assert!(!exec.device_faulted());
    // A context that the replay names twice.
    let mut exec = restored_from(&mut frozen);
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextReady, 1, 0, 0)));
    assert_eq!(exec.handle_record(&restore, &[]), Some(completion(CompletionKind::ContextLost, 1, 0, EEXIST)));
    // The context of another process is not touched.
    create(&mut exec, 2);
    let s = clear_and_read(2);
    assert_eq!(exec.answer(&submit(2, 1, s.len(), &[(KGPU_ACCESS_WRITE, &[ext(0x2000, 64)])]), &s), retired(2, 1));
}

#[test]
fn duplicate_bo_create_faults_device() {
    // Anything the kernel could not have sent is a protocol violation.
    for (setup, bad) in [
        (Some(bo_create(3, 4, 4, ARGB8888)), bo_create(3, 4, 4, ARGB8888)),
        (None, bo_destroy(9)),
        (None, bo_create(3, 4, 4, 0x3631_4752)), // RGB565: no kgpu BO
        (None, bo_create(0, 4, 4, ARGB8888)),
        (None, bo_record(SubmissionKind::BoCreate, 7, &wasm_posix_shared::kgpu::BoCreatePayload {
            bo: 3, width: 4, height: 4, fourcc: ARGB8888 }.encode())),
        (None, bo_record(SubmissionKind::BoDestroy, 0, &[1, 0, 0, 0, 1, 0, 0, 0])),
    ] {
        let mut exec = recording();
        create(&mut exec, 7);
        if let Some(record) = setup {
            exec.handle_record(&record, &[]);
        }
        assert_eq!(exec.handle_record(&bad, &[]), None);
        assert!(exec.device_faulted(), "{bad:?}");
        assert_eq!(exec.backend().diags.len(), 1);
    }
}

#[test]
fn bo_create_oom_fails_only_its_users() {
    // Review I1: storage belongs to no context, so no context is charged
    // for it. Task 6 review C1: an allocation the renderer refuses for
    // memory must not fault the device either, or a restart's replay of
    // the same BO would fault it again until the restart policy gave up
    // for every process. The BO is kept with no storage; listing it
    // faults nothing, and only a context that writes it faults, with
    // ENOMEM (Task 7 review M2).
    for flag in [true, false] {
        let mut exec = recording();
        create(&mut exec, 1);
        create(&mut exec, 2);
        let s = first_clear(1);
        assert_eq!(handle(&mut exec, &submit(1, 10, s.len(), &[]), &s), vec![]);
        if flag {
            exec.backend_mut().raise_on =
                Some(|call| matches!(call, Call::BoCreate { .. }).then_some(crate::backend::GL_OUT_OF_MEMORY));
        } else {
            exec.backend_mut().bo_create_result = Err(-12);
        }
        assert_eq!(exec.handle_record(&bo_create(3, 4096, 4096, ARGB8888), &[]), Some(retired(0, 0)));
        assert!(!exec.device_faulted(), "flag {flag}");
        assert_eq!(exec.bos().get(&3).map(|bo| bo.stored), Some(false));
        // Context 1 is not charged: its run was checked and posted.
        assert_eq!(exec.backend().checked.last().map(|&(_, ok)| ok), Some(true));
        assert!(exec.backend().diags.iter().all(|d| !d.contains("context 1")), "{:?}", exec.backend().diags);
        exec.backend_mut().raise_on = None;
        exec.backend_mut().bo_create_result = Ok(());
        let s = first_clear(2);
        assert_eq!(handle(&mut exec, &submit_listing(2, 11, &s, &[(KGPU_ACCESS_WRITE, 3)]), &s), vec![],
            "listing it alone");
        assert!(!exec.device_faulted());
        let s = clear_only(1);
        assert_eq!(handle(&mut exec, &submit(1, 12, s.len(), &[]), &s), vec![], "context 1 still runs");
        // Its destroy is an ordinary one.
        assert_eq!(exec.handle_record(&bo_destroy(3), &[]), Some(retired(0, 0)));
        assert!(!exec.bos().contains_key(&3));
    }
}

#[test]
fn bo_create_other_refusal_faults_device() {
    // A refusal other than memory, once the kernel bounds every BO, is an
    // executor or renderer defect: the device faults, no context.
    let mut exec = recording();
    exec.backend_mut().raise_on =
        Some(|call| matches!(call, Call::BoCreate { .. }).then_some(0x0501));
    assert_eq!(exec.handle_record(&bo_create(3, 4, 4, ARGB8888), &[]), None);
    assert!(exec.device_faulted());
}

#[test]
fn bo_create_out_of_range_is_a_protocol_violation() {
    // Task 6 review C1: the kernel refuses a BO past MAX_SURFACE_DIM, so a
    // BoCreate naming one disagrees with the kernel; it never reaches
    // WebGL.
    for (w, h) in [(0, 4), (4, 0), (MAX_SURFACE_DIM + 1, 4), (4, MAX_SURFACE_DIM + 1), (16384, 16384)] {
        let mut exec = recording();
        assert_eq!(exec.handle_record(&bo_create(3, w, h, ARGB8888), &[]), None, "{w}x{h}");
        assert!(exec.device_faulted());
        assert!(exec.backend().calls.iter().all(|c| !matches!(c, Call::BoCreate { .. })), "{w}x{h}");
    }
}

#[test]
fn device_table_counts_against_the_persistent_ceiling() {
    // Task 6 review M3: each device BO entry is accounted (Ruling F9). One
    // past the ceiling gets no storage, as a refused allocation does.
    let mut exec = recording();
    let before = exec.persistent_bytes();
    assert_eq!(exec.handle_record(&bo_create(3, 4, 4, ARGB8888), &[]), Some(retired(0, 0)));
    let entry = exec.persistent_bytes() - before;
    assert!(entry > 0);
    exec.set_ceiling(exec.persistent_bytes());
    assert_eq!(exec.handle_record(&bo_create(4, 4, 4, ARGB8888), &[]), Some(retired(0, 0)));
    assert_eq!(exec.bos().get(&4).map(|bo| bo.stored), Some(false));
    assert_eq!(exec.backend().calls.iter().filter(|c| matches!(c, Call::BoCreate { .. })).count(), 1);
    assert_eq!(exec.handle_record(&bo_destroy(3), &[]), Some(retired(0, 0)));
    assert_eq!(exec.handle_record(&bo_destroy(4), &[]), Some(retired(0, 0)));
    assert_eq!(exec.persistent_bytes(), before);
}

#[test]
fn unknown_listed_bo_faults_device() {
    let mut exec = recording();
    create(&mut exec, 1);
    let s = first_clear(1);
    assert_eq!(exec.handle_record(&submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 4)]), &s),
        Some(completion(CompletionKind::ContextLost, 1, 10, EIO)));
    assert!(exec.device_faulted());
}

// --- BO surfaces, EGLImage siblings and zero on fault (slice 5 Task 7) ---

/// The window surface the BO tests make, and a sibling texture's name.
const WINDOW: u32 = 7;
const SIBLING: u32 = 9;

/// A stream that makes window `WINDOW` (anchor entry 1, color entry
/// `color`, both BO entries of `submit_listing`), binds it and clears it.
fn window_clear(context: u32, color: u32) -> Vec<u8> {
    stream(context, |e| {
        e.command(&Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits: 24, stencil_bits: 8, samples: 0 }).unwrap();
        e.command(&Command::SurfaceColor { surface: WINDOW, buffer: color }).unwrap();
        e.surface_bind(WINDOW).unwrap();
        e.viewport(0, 0, 4, 4).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
    })
}

/// A device table of 4x4 BOs `bos`.
fn with_bos(exec: &mut Executor<RecordingBackend>, bos: &[u32]) {
    for &bo in bos {
        assert_eq!(exec.handle_record(&bo_create(bo, 4, 4, ARGB8888), &[]), Some(retired(0, 0)));
    }
}

#[test]
fn surface_color_renders_into_listed_bo() {
    // The window's color is the frame BO itself: the clear goes straight
    // to it, with no copy op (ruling G9).
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3, 4]);
    let s = window_clear(1, 2);
    assert_eq!(handle(&mut exec, &submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &s),
        vec![]);
    let calls: Vec<_> = exec.backend().calls.iter().filter(|c| !matches!(c, Call::BoCreate { .. } | Call::CreateContext { .. })).cloned().collect();
    assert_eq!(&calls[..3], &[
        Call::SurfaceBo { context: 1, surface: WINDOW, anchor: 3, width: 4, height: 4, rgb_only: false, depth_bits: 24, stencil_bits: 8, samples: 0 },
        Call::SurfaceColor { context: 1, surface: WINDOW, bo: Some(4) },
        Call::BindSurface { context: 1, surface: WINDOW },
    ]);
    assert!(calls.iter().any(|c| matches!(c, Call::Clear { context: 1, .. })));
    assert!(calls.iter().all(|c| !matches!(c, Call::TextureCopy { .. } | Call::TextureCopySub { .. } | Call::TextureBlitSub { .. })));
}

#[test]
fn stream_using_unlisted_bo_faults_eacces() {
    // A stream touches a BO-backed object only in a submission that lists
    // its BO (ruling G9); the refusal comes before anything runs.
    for (listing, why) in [
        (vec![(KGPU_ACCESS_READ, 3)], "color not listed"),
        (vec![(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_READ, 4)], "color listed READ"),
        (vec![(KGPU_ACCESS_WRITE, 4), (KGPU_ACCESS_WRITE, 4)], "anchor not listed"),
    ] {
        let mut exec = recording();
        create(&mut exec, 1);
        with_bos(&mut exec, &[3, 4]);
        let before = exec.backend().calls.len();
        let s = window_clear(1, 2);
        let record = submit_listing(1, 10, &s, &listing);
        let expected = if why == "anchor not listed" {
            // Entry 1 is then the WRITE frame, which an anchor must not be.
            EACCES
        } else if why == "color not listed" {
            EINVAL
        } else {
            EACCES
        };
        assert_eq!(exec.handle_record(&record, &s), Some(completion(CompletionKind::ContextLost, 1, 10, expected)), "{why}");
        assert!(exec.backend().calls[before..].iter().all(|c| !matches!(c, Call::SurfaceBo { .. } | Call::Clear { .. })), "{why}");
    }
    // A later stream that clears the bound window must list it again.
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3, 4]);
    let s = window_clear(1, 2);
    handle(&mut exec, &submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &s);
    let again = clear_only(1);
    assert_eq!(exec.handle_record(&submit_listing(1, 11, &again, &[(KGPU_ACCESS_READ, 3)]), &again),
        Some(completion(CompletionKind::ContextLost, 1, 11, EACCES)));
}

/// Make texture `SIBLING` a sibling of the BO at entry 1, set its
/// MIN_FILTER to `filter`, and bind it on unit 0.
fn sibling_draw(filter: u32) -> Vec<Command> {
    vec![
        Command::TextureCreate { texture: SIBLING, target: tex::TEXTURE_2D },
        Command::TextureFromBo { texture: SIBLING, buffer: 1 },
        Command::TextureParam { texture: SIBLING, pname: tex::TEXTURE_MIN_FILTER, value: filter },
        Command::TextureBind { unit: 0, target: tex::TEXTURE_2D, texture: SIBLING },
    ]
}

#[test]
fn sibling_sampler_params_per_context() {
    // Two contexts' siblings of one BO: each sets its own parameter, sent
    // for its own texture (the backend keeps it in that texture's sampler).
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    with_bos(&mut exec, &[3]);
    for (context, filter, seqno) in [(1, tex::NEAREST, 10), (2, tex::LINEAR, 11)] {
        let s = encode_for(context, &sibling_draw(filter));
        assert_eq!(handle(&mut exec, &submit_listing(context, seqno, &s, &[(KGPU_ACCESS_READ, 3)]), &s), vec![],
            "context {context}");
    }
    let params: Vec<_> = exec.backend().calls.iter().filter_map(|c| match *c {
        Call::TextureParam { context, texture: SIBLING, value, .. } => Some((context, value)),
        _ => None,
    }).collect();
    assert_eq!(params, vec![(1, tex::NEAREST), (2, tex::LINEAR)]);
    assert!(exec.backend().calls.contains(&Call::TextureFromBo { context: 1, texture: SIBLING, bo: 3 }));
    assert!(exec.backend().calls.contains(&Call::TextureFromBo { context: 2, texture: SIBLING, bo: 3 }));
}

#[test]
fn draw_sampling_a_sibling_needs_its_bo_listed() {
    let mut exec = draw_ready();
    with_bos(&mut exec, &[3]);
    let s = encode_for(7, &sibling_draw(tex::NEAREST));
    assert_eq!(handle(&mut exec, &submit_listing(7, 2, &s, &[(KGPU_ACCESS_READ, 3)]), &s), vec![]);
    let draw = encode_for(7, &[Command::Draw { mode: draw::TRIANGLES, first: 0, count: 3 }]);
    assert_eq!(handle(&mut exec, &submit_listing(7, 3, &draw, &[(KGPU_ACCESS_READ, 3)]), &draw), vec![]);
    assert_eq!(exec.handle_record(&submit_listing(7, 4, &draw, &[]), &draw),
        Some(completion(CompletionKind::ContextLost, 7, 4, EACCES)));
}

#[test]
fn respecify_orphans_sibling() {
    // TextureImage on a sibling makes it a fresh texture: drawing with it
    // no longer needs the BO, and an upload no longer writes it.
    let mut exec = draw_ready();
    with_bos(&mut exec, &[3]);
    let s = encode_for(7, &sibling_draw(tex::NEAREST));
    assert_eq!(handle(&mut exec, &submit_listing(7, 2, &s, &[(KGPU_ACCESS_READ, 3)]), &s), vec![]);
    let image = kgpu_stream::TextureImage {
        texture: SIBLING, face: tex::TEXTURE_2D, level: 0, internalformat: tex::RGBA, width: 1, height: 1,
        format: tex::RGBA, type_: tex::UNSIGNED_BYTE, buffer: tex::NO_BUFFER,
        buffer_offset: 0,
    };
    let s = encode_for(7, &[Command::TextureImage(image), Command::Draw { mode: draw::TRIANGLES, first: 0, count: 3 }]);
    assert_eq!(handle(&mut exec, &submit_listing(7, 3, &s, &[]), &s), vec![], "orphaned: no BO needed");
    assert!(exec.backend().calls.iter().any(|c| matches!(c, Call::Draw { context: 7, .. })));
}

#[test]
fn surface_color_size_mismatch_einval() {
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3]);
    assert_eq!(exec.handle_record(&bo_create(4, 8, 4, ARGB8888), &[]), Some(retired(0, 0)));
    let s = window_clear(1, 2);
    assert_eq!(exec.handle_record(&submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &s),
        Some(completion(CompletionKind::ContextLost, 1, 10, EINVAL)));
}

#[test]
fn depth_shared_across_frame_bos_by_anchor() {
    // One window, three frames: one SurfaceBo (one depth storage, keyed by
    // the anchor in the backend), three colors.
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3, 4, 5, 6]);
    let s = window_clear(1, 2);
    handle(&mut exec, &submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &s);
    for (seqno, frame) in [(11, 5), (12, 6)] {
        let s = stream(1, |e| {
            e.command(&Command::SurfaceColor { surface: WINDOW, buffer: 2 }).unwrap();
            e.clear(CLEAR_COLOR_BIT | CLEAR_DEPTH_BIT).unwrap();
        });
        assert_eq!(handle(&mut exec, &submit_listing(1, seqno, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, frame)]), &s),
            vec![]);
    }
    let calls = &exec.backend().calls;
    assert_eq!(calls.iter().filter(|c| matches!(c, Call::SurfaceBo { anchor: 3, .. })).count(), 1);
    let colors: Vec<_> = calls.iter().filter_map(|c| match *c { Call::SurfaceColor { bo, .. } => Some(bo), _ => None }).collect();
    assert_eq!(colors, vec![Some(4), Some(5), Some(6)]);
}

#[test]
fn anchor_never_written() {
    // The idle back is the window's identity, never its color (ruling G9):
    // a SurfaceColor naming it is refused, and a faulted window run zeroes
    // only the frame it drew.
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3, 4]);
    let s = stream(1, |e| {
        e.command(&Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 0 }).unwrap();
        e.command(&Command::SurfaceColor { surface: WINDOW, buffer: 1 }).unwrap();
    });
    assert_eq!(exec.handle_record(&submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ | KGPU_ACCESS_WRITE, 3)]), &s),
        Some(completion(CompletionKind::ContextLost, 1, 10, EINVAL)));
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3, 4]);
    exec.backend_mut().raise_on = Some(refuse_clears_of_1);
    let s = window_clear(1, 2);
    handle(&mut exec, &submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ | KGPU_ACCESS_WRITE, 3), (KGPU_ACCESS_WRITE, 4)]), &s);
    end_pump(&mut exec);
    assert_eq!(exec.faulted_write_bos, vec![(1, vec![4])]);
    assert!(!exec.backend().calls.contains(&Call::ZeroBo { bo: 3 }));
}

#[test]
fn faulted_run_bo_writes_zeroed() {
    // A run draws into a window frame and uploads into a sibling, then a
    // refusal fails its check. Before the next record runs, both BOs are
    // zeroed in a device run; the run's readback is dropped; the context
    // faults. A BO the run listed WRITE but never wrote is left alone.
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    with_bos(&mut exec, &[3, 4, 5, 6]);
    exec.backend_mut().raise_on = Some(refuse_clears_of_1);
    let upload = kgpu_stream::TextureSubImage {
        texture: SIBLING, face: tex::TEXTURE_2D, level: 0, x: 0, y: 0, width: 1, height: 1,
        format: tex::RGBA, type_: tex::UNSIGNED_BYTE, buffer: 4,
        buffer_offset: 0,
    };
    let s = stream(1, |e| {
        e.command(&Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 0 }).unwrap();
        e.command(&Command::SurfaceColor { surface: WINDOW, buffer: 2 }).unwrap();
        e.surface_bind(WINDOW).unwrap();
        e.texture_create(SIBLING, tex::TEXTURE_2D).unwrap();
        e.command(&Command::TextureFromBo { texture: SIBLING, buffer: 3 }).unwrap();
        e.command(&Command::TextureSubImage(upload)).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
        e.read_pixels(0, 0, 4, 4, 0x1401, 0).unwrap();
    });
    let dst = [ext(0x2000, 64)];
    let src = [ext(0x3000, 4)];
    let mut out = vec![0u8; 4096];
    let specs = [
        BufferSpec { access: KGPU_ACCESS_WRITE, bo: 0, extents: &dst },
        BufferSpec { access: KGPU_ACCESS_READ | KGPU_ACCESS_BO, bo: 3, extents: &[] },
        BufferSpec { access: KGPU_ACCESS_WRITE | KGPU_ACCESS_BO, bo: 4, extents: &[] },
        BufferSpec { access: KGPU_ACCESS_WRITE | KGPU_ACCESS_BO, bo: 5, extents: &[] },
        BufferSpec { access: KGPU_ACCESS_READ, bo: 0, extents: &src },
        BufferSpec { access: KGPU_ACCESS_WRITE | KGPU_ACCESS_BO, bo: 6, extents: &[] },
    ];
    let n = encode_submission(&mut out, &SubmissionHeader { kind: SubmissionKind::Submit, context: 1, seqno: 10 },
        &[ext(0x1000, s.len() as u32)], &specs, &[]).unwrap();
    out.truncate(n);
    exec.backend_mut().guest = vec![0u8; 0x4000];
    // The read is the run's branch check: the refused clear fails it there.
    assert_eq!(exec.handle_record(&out, &s), Some(completion(CompletionKind::ContextLost, 1, 10, EPROTO)));
    // In the order the stream wrote them: the window bind (GL renders
    // into its frame from then on, Task 7 review I3), then the upload.
    assert_eq!(exec.faulted_write_bos, vec![(1, vec![4, 5])]);
    let calls = &exec.backend().calls;
    let zeroed: Vec<_> = calls.iter().enumerate().filter_map(|(i, c)| match *c { Call::ZeroBo { bo } => Some((i, bo)), _ => None }).collect();
    assert_eq!(zeroed.iter().map(|&(_, bo)| bo).collect::<Vec<_>>(), vec![4, 5]);
    let destroyed = calls.iter().position(|c| matches!(c, Call::DestroyContext { context: 1 })).unwrap();
    assert!(zeroed.iter().all(|&(i, _)| i < destroyed), "zeroed before the fault is reported");
    // The readback was dropped (its run failed), and the zeroing was a
    // device run of its own, checked on both sides.
    assert_eq!(exec.backend().checked.last().map(|&(_, ok)| ok), Some(false));
    assert!(!exec.device_faulted());
    // Context 2's next record runs only after all of it.
    exec.backend_mut().raise_on = None;
    let b = clear_and_read(2);
    let before = exec.backend().calls.len();
    handle(&mut exec, &with_write(2, 11, &b), &b);
    assert!(exec.backend().calls[before..].iter().all(|c| !matches!(c, Call::ZeroBo { .. })));
}

#[test]
fn zero_failure_faults_device() {
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3, 4]);
    exec.backend_mut().raise_on = Some(refuse_clears_of_1);
    exec.backend_mut().zero_bo_result = Err(EIO);
    let s = window_clear(1, 2);
    handle(&mut exec, &submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &s);
    end_pump(&mut exec);
    assert!(exec.device_faulted());
    assert!(exec.backend().diags.iter().any(|d| d.contains("zeroing")), "{:?}", exec.backend().diags);
}

// --- Task 7 review C1/I3: framebuffers follow a sibling's storage ---

const FRAMEBUFFER: u32 = 11;
const RB_SIBLING: u32 = 12;

/// The attach of the color point of `FRAMEBUFFER` to `name` of `kind`.
fn color_attach(kind: u32, name: u32) -> Call {
    let target = if kind == fb::TEXTURE { tex::TEXTURE_2D } else { fb::RENDERBUFFER };
    Call::FramebufferAttach { context: 1, attach: kgpu_stream::FramebufferAttach {
        framebuffer: FRAMEBUFFER, attachment: fb::COLOR_ATTACHMENT0, kind, name, target, level: 0 } }
}

/// The calls a stream of `commands` made, with BO entry 1 naming BO 3
/// at `access`, after the device setup.
fn sibling_calls(commands: &[Command], access: u32) -> (Vec<Call>, Vec<Completion>) {
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3]);
    let before = exec.backend().calls.len();
    let s = encode_for(1, commands);
    let done = handle(&mut exec, &submit_listing(1, 10, &s, &[(access, 3)]), &s);
    (exec.backend().calls[before..].to_vec(), done)
}

fn plain_image(texture: u32) -> Command {
    Command::TextureImage(kgpu_stream::TextureImage {
        texture, face: tex::TEXTURE_2D, level: 0, internalformat: tex::RGBA, width: 1, height: 1,
        format: tex::RGBA, type_: tex::UNSIGNED_BYTE, buffer: tex::NO_BUFFER,
        buffer_offset: 0,
    })
}

#[test]
fn respecified_sibling_is_reattached_where_attached() {
    // C1: re-specifying an attached sibling gives it storage of its own
    // (orphaning), so every framebuffer point that names it is attached
    // again, after the re-specification, from the executor: GL would
    // otherwise keep the BO's texture attached there.
    let rw = KGPU_ACCESS_READ | KGPU_ACCESS_WRITE;
    let (calls, done) = sibling_calls(&[
        Command::TextureCreate { texture: SIBLING, target: tex::TEXTURE_2D },
        Command::TextureFromBo { texture: SIBLING, buffer: 1 },
        Command::FramebufferCreate { framebuffer: FRAMEBUFFER },
        attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::TEXTURE, SIBLING, tex::TEXTURE_2D),
        plain_image(SIBLING),
    ], rw);
    assert_eq!(done, vec![]);
    let image = calls.iter().position(|c| matches!(c, Call::TextureImage { .. })).unwrap();
    let attaches: Vec<usize> = calls.iter().enumerate().filter(|(_, c)| **c == color_attach(fb::TEXTURE, SIBLING)).map(|(i, _)| i).collect();
    assert_eq!(attaches.len(), 2, "{calls:?}");
    assert!(attaches[1] > image, "re-attached after the re-specification");
    // A renderbuffer sibling re-specified by storage, likewise.
    let (calls, done) = sibling_calls(&[
        rb_create(RB_SIBLING),
        Command::RenderbufferFromBo { renderbuffer: RB_SIBLING, buffer: 1 },
        Command::FramebufferCreate { framebuffer: FRAMEBUFFER },
        attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, RB_SIBLING, fb::RENDERBUFFER),
        rb_storage(RB_SIBLING, fb::RGBA8, 4, 4),
    ], rw);
    assert_eq!(done, vec![]);
    let storage = calls.iter().position(|c| matches!(c, Call::RenderbufferStorage { .. })).unwrap();
    let attaches: Vec<usize> = calls.iter().enumerate().filter(|(_, c)| **c == color_attach(fb::RENDERBUFFER, RB_SIBLING)).map(|(i, _)| i).collect();
    assert_eq!(attaches.len(), 2, "{calls:?}");
    assert!(attaches[1] > storage);
    // A texture that never was a sibling keeps its WebGL object across a
    // re-specification: nothing is attached again.
    let (calls, _) = sibling_calls(&[
        Command::TextureCreate { texture: SIBLING, target: tex::TEXTURE_2D },
        plain_image(SIBLING),
        Command::FramebufferCreate { framebuffer: FRAMEBUFFER },
        attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::TEXTURE, SIBLING, tex::TEXTURE_2D),
        plain_image(SIBLING),
    ], rw);
    assert_eq!(calls.iter().filter(|c| **c == color_attach(fb::TEXTURE, SIBLING)).count(), 1);
}

#[test]
fn texture_from_bo_on_attached_texture_reattaches_and_writes() {
    // C1, the reverse case: an attached texture made a sibling renders
    // into the BO from then on, so it is attached again after
    // `TextureFromBo`; GL binds the framebuffer to attach, so the BO is a
    // write of the run and needs WRITE.
    let commands = [
        Command::TextureCreate { texture: SIBLING, target: tex::TEXTURE_2D },
        plain_image(SIBLING),
        Command::FramebufferCreate { framebuffer: FRAMEBUFFER },
        attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::TEXTURE, SIBLING, tex::TEXTURE_2D),
        Command::TextureFromBo { texture: SIBLING, buffer: 1 },
    ];
    let (calls, done) = sibling_calls(&commands, KGPU_ACCESS_READ | KGPU_ACCESS_WRITE);
    assert_eq!(done, vec![]);
    let from = calls.iter().position(|c| matches!(c, Call::TextureFromBo { .. })).unwrap();
    assert!(calls[from..].contains(&color_attach(fb::TEXTURE, SIBLING)), "{calls:?}");
    let (_, done) = sibling_calls(&commands, KGPU_ACCESS_READ);
    assert_eq!(done, vec![completion(CompletionKind::ContextLost, 1, 10, EACCES)]);
}

#[test]
fn bound_sibling_framebuffer_is_written_whatever_the_model_targets() {
    // I3: attaching a sibling binds its framebuffer in GL. If a later
    // bind is refused, GL still holds that framebuffer, so draws the
    // stream model attributes to the pbuffer write the BO: it must be in
    // the run's writes, and zeroed when the run faults.
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3]);
    exec.backend_mut().raise_on = Some(refuse_clears_of_1);
    let s = encode_for(1, &[
        Command::SurfaceCreate { surface: 1, width: 4, height: 4, depth_bits: 0, stencil_bits: 0, format: 0 },
        Command::SurfaceBind { surface: 1 },
        Command::TextureCreate { texture: SIBLING, target: tex::TEXTURE_2D },
        Command::TextureFromBo { texture: SIBLING, buffer: 1 },
        Command::FramebufferCreate { framebuffer: FRAMEBUFFER },
        attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::TEXTURE, SIBLING, tex::TEXTURE_2D),
        Command::Clear { mask: CLEAR_COLOR_BIT },
    ]);
    handle(&mut exec, &submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ | KGPU_ACCESS_WRITE, 3)]), &s);
    end_pump(&mut exec);
    assert_eq!(exec.faulted_write_bos, vec![(1, vec![3])]);
    assert!(exec.backend().calls.contains(&Call::ZeroBo { bo: 3 }));
    // Binding a framebuffer whose color is a sibling needs WRITE too.
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3]);
    let setup = encode_for(1, &[
        Command::TextureCreate { texture: SIBLING, target: tex::TEXTURE_2D },
        Command::TextureFromBo { texture: SIBLING, buffer: 1 },
        Command::FramebufferCreate { framebuffer: FRAMEBUFFER },
        attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::TEXTURE, SIBLING, tex::TEXTURE_2D),
    ]);
    assert_eq!(handle(&mut exec, &submit_listing(1, 10, &setup, &[(KGPU_ACCESS_READ | KGPU_ACCESS_WRITE, 3)]), &setup), vec![]);
    let bind = encode_for(1, &[Command::FramebufferBind { framebuffer: FRAMEBUFFER }]);
    assert_eq!(handle(&mut exec, &submit_listing(1, 11, &bind, &[(KGPU_ACCESS_READ, 3)]), &bind),
        vec![completion(CompletionKind::ContextLost, 1, 11, EACCES)]);
    // So a READ-listed sibling can never be left bound in GL: attaching
    // one is refused at planning, before GL attaches (and binds) anything.
    let (calls, done) = sibling_calls(&[
        Command::TextureCreate { texture: SIBLING, target: tex::TEXTURE_2D },
        Command::TextureFromBo { texture: SIBLING, buffer: 1 },
        Command::FramebufferCreate { framebuffer: FRAMEBUFFER },
        attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::TEXTURE, SIBLING, tex::TEXTURE_2D),
    ], KGPU_ACCESS_READ);
    assert_eq!(done, vec![completion(CompletionKind::ContextLost, 1, 10, EACCES)]);
    assert!(!calls.iter().any(|c| matches!(c, Call::FramebufferAttach { .. })));
}

#[test]
fn blit_reads_its_read_framebuffer_s_bos_and_writes_its_draw_framebuffer_s() {
    // A sibling read by a blit needs only READ; one written needs WRITE.
    // Neither framebuffer is bound: the blit names both.
    use kgpu_stream::BlitFramebuffer;
    let blit = |read, draw| {
        Command::BlitFramebuffer(BlitFramebuffer {
            read, draw, src: [0, 0, 4, 4], dst: [0, 0, 4, 4], mask: CLEAR_COLOR_BIT, filter: tex::NEAREST,
            resolve: Default::default(),
        })
    };
    let setup = [
        Command::TextureCreate { texture: SIBLING, target: tex::TEXTURE_2D },
        Command::TextureFromBo { texture: SIBLING, buffer: 1 },
        Command::FramebufferCreate { framebuffer: FRAMEBUFFER },
        attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::TEXTURE, SIBLING, tex::TEXTURE_2D),
        Command::FramebufferCreate { framebuffer: 9 },
    ];
    let rw = KGPU_ACCESS_READ | KGPU_ACCESS_WRITE;
    for (read, draw, access, lost) in
        [(FRAMEBUFFER, 9, KGPU_ACCESS_READ, false), (9, FRAMEBUFFER, KGPU_ACCESS_READ, true), (9, FRAMEBUFFER, rw, false)]
    {
        let mut exec = recording();
        create(&mut exec, 1);
        with_bos(&mut exec, &[3]);
        let s = encode_for(1, &setup);
        assert_eq!(handle(&mut exec, &submit_listing(1, 10, &s, &[(rw, 3)]), &s), vec![]);
        let s = encode_for(1, &[blit(read, draw)]);
        let done = handle(&mut exec, &submit_listing(1, 11, &s, &[(access, 3)]), &s);
        let want = if lost { vec![completion(CompletionKind::ContextLost, 1, 11, EACCES)] } else { vec![] };
        assert_eq!(done, want, "read {read} draw {draw}");
    }
}

#[test]
fn storage_less_bo_reads_zero_and_faults_only_writers() {
    // Task 7 review M2: a BO the renderer refused storage for. A context
    // that samples it (a compositor importing a client's buffer) gets a
    // texture of zeros of the BO's size and runs on; a context that
    // renders into it faults with ENOMEM before anything runs.
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    with_bos(&mut exec, &[4]);
    exec.backend_mut().bo_create_result = Err(-12);
    assert_eq!(exec.handle_record(&bo_create(3, 4, 4, XBGR8888), &[]), Some(retired(0, 0)));
    exec.backend_mut().bo_create_result = Ok(());
    assert_eq!(exec.bos().get(&3).map(|bo| bo.stored), Some(false));
    let sample = encode_for(1, &sibling_draw(tex::NEAREST));
    let before = exec.backend().calls.len();
    assert_eq!(handle(&mut exec, &submit_listing(1, 10, &sample, &[(KGPU_ACCESS_READ | KGPU_ACCESS_WRITE, 3)]), &sample),
        vec![]);
    let calls = &exec.backend().calls[before..];
    assert!(!calls.iter().any(|c| matches!(c, Call::TextureFromBo { .. })), "{calls:?}");
    assert!(calls.iter().any(|c| matches!(c, Call::TextureImage { context: 1, image, src: None }
        if image.texture == SIBLING && (image.width, image.height, image.format) == (4, 4, tex::RGB))), "{calls:?}");
    // Rendering into it: a window whose frame it is (anchor BO 4).
    let s = window_clear(2, 2);
    let before = exec.backend().calls.len();
    assert_eq!(exec.handle_record(&submit_listing(2, 11, &s, &[(KGPU_ACCESS_READ, 4), (KGPU_ACCESS_WRITE, 3)]), &s),
        Some(completion(CompletionKind::ContextLost, 2, 11, ENOMEM)));
    assert!(!exec.backend().calls[before..].iter().any(|c| matches!(c, Call::SurfaceColor { .. } | Call::Clear { .. })));
    assert!(!exec.device_faulted());
    // The sampling context is untouched.
    let s = encode_for(1, &[Command::TextureParam { texture: SIBLING, pname: tex::TEXTURE_MIN_FILTER, value: tex::LINEAR }]);
    assert_eq!(handle(&mut exec, &submit_listing(1, 12, &s, &[(KGPU_ACCESS_READ, 3)]), &s), vec![]);
}

/// A stream that makes window `WINDOW` of `samples` samples with depth 24
/// and stencil 8 (anchor entry 1, color entry 2), binds it, clears it and
/// resolves it.
fn multisampled_window_clear(context: u32, samples: u8) -> Vec<u8> {
    stream(context, |e| {
        e.command(&Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits: 24, stencil_bits: 8, samples }).unwrap();
        e.command(&Command::SurfaceColor { surface: WINDOW, buffer: 2 }).unwrap();
        e.surface_bind(WINDOW).unwrap();
        e.viewport(0, 0, 4, 4).unwrap();
        e.clear(CLEAR_COLOR_BIT | CLEAR_DEPTH_BIT).unwrap();
        e.command(&Command::SurfaceResolve { surface: WINDOW }).unwrap();
    })
}

#[test]
fn multisampled_window_clears_its_samples_and_resolves_into_its_frame() {
    // Stream version 24: the window's storage has its samples, the clear
    // goes to it through the bound window, and the resolve writes the
    // frame the window names, so a fault zeroes that frame.
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3, 4]);
    let s = multisampled_window_clear(1, 4);
    let listing = [(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)];
    assert_eq!(handle(&mut exec, &submit_listing(1, 10, &s, &listing), &s), vec![]);
    let calls: Vec<_> = exec
        .backend()
        .calls
        .iter()
        .filter(|c| matches!(c, Call::SurfaceBo { .. } | Call::Clear { .. } | Call::SurfaceResolve { .. }))
        .cloned()
        .collect();
    assert_eq!(calls, vec![
        Call::SurfaceBo { context: 1, surface: WINDOW, anchor: 3, width: 4, height: 4, rgb_only: false, depth_bits: 24, stencil_bits: 8, samples: 4 },
        Call::Clear { context: 1, mask: CLEAR_COLOR_BIT | CLEAR_DEPTH_BIT },
        Call::SurfaceResolve { context: 1, surface: WINDOW },
    ]);
    // A later stream that only resolves must list the frame WRITE.
    let resolve = encode_for(1, &[Command::SurfaceResolve { surface: WINDOW }]);
    assert_eq!(handle(&mut exec, &submit_listing(1, 11, &resolve, &listing), &resolve), vec![]);
    assert_eq!(exec.handle_record(&submit_listing(1, 12, &resolve, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_READ, 4)]), &resolve),
        Some(completion(CompletionKind::ContextLost, 1, 12, EACCES)));
}

#[test]
fn surface_resolve_needs_a_multisampled_window_with_a_frame() {
    // Each refusal comes before anything runs.
    let listing = [(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)];
    let cases: [(&str, Vec<Command>, i32); 5] = [
        ("more samples than MAX_SAMPLES", vec![Command::SurfaceBo {
            surface: WINDOW, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: kgpu_stream::limits::MAX_SAMPLES as u8 + 1,
        }], EINVAL),
        ("a single-sampled window", vec![
            Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 0 },
            Command::SurfaceColor { surface: WINDOW, buffer: 2 },
            Command::SurfaceResolve { surface: WINDOW },
        ], EINVAL),
        ("no frame yet", vec![
            Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 4 },
            Command::SurfaceResolve { surface: WINDOW },
        ], EINVAL),
        ("the frame detached", vec![
            Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 4 },
            Command::SurfaceColor { surface: WINDOW, buffer: 2 },
            Command::SurfaceColor { surface: WINDOW, buffer: kgpu_stream::SURFACE_COLOR_NONE },
            Command::SurfaceResolve { surface: WINDOW },
        ], EINVAL),
        ("no such surface", vec![Command::SurfaceResolve { surface: WINDOW }], ENOENT),
    ];
    for (why, commands, errno) in cases {
        let mut exec = recording();
        create(&mut exec, 1);
        with_bos(&mut exec, &[3, 4]);
        let before = exec.backend().calls.len();
        let s = encode_for(1, &commands);
        assert_eq!(exec.handle_record(&submit_listing(1, 10, &s, &listing), &s),
            Some(completion(CompletionKind::ContextLost, 1, 10, errno)), "{why}");
        assert!(exec.backend().calls[before..].iter().all(|c| !matches!(c, Call::SurfaceBo { .. } | Call::SurfaceResolve { .. })),
            "{why}");
    }
}

#[test]
fn multisampled_window_storage_counts_each_sample_plane() {
    // A window's samples are device storage at the BO rate per plane and
    // sample: a color plane, and a depth and stencil plane if it has
    // either. Over 2048x2048 frames (16 MiB a plane), two 4096x4096 BOs
    // and the window's two frames leave 96 MiB of the 256 MiB budget: 4
    // samples of color (64 MiB) fit, 4 of color and depth (128 MiB) do
    // not, and the refused stream makes no storage.
    let (max, side) = (kgpu_stream::MAX_SURFACE_DIM, 2048);
    let setup = |exec: &mut Executor<RecordingBackend>| {
        create(exec, 1);
        for bo in [5, 6] {
            assert_eq!(exec.handle_record(&bo_create(bo, max, max, ARGB8888), &[]), Some(retired(0, 0)));
        }
        for bo in [3, 4] {
            assert_eq!(exec.handle_record(&bo_create(bo, side, side, ARGB8888), &[]), Some(retired(0, 0)));
        }
    };
    let window = |depth_bits: u8, stencil_bits: u8| {
        encode_for(1, &[
            Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits, stencil_bits, samples: 4 },
            Command::SurfaceColor { surface: WINDOW, buffer: 2 },
        ])
    };
    let listing = [(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)];
    let mut exec = recording();
    setup(&mut exec);
    let s = window(24, 8);
    assert_eq!(exec.handle_record(&submit_listing(1, 10, &s, &listing), &s),
        Some(completion(CompletionKind::ContextLost, 1, 10, ENOMEM)));
    assert!(!exec.backend().calls.iter().any(|c| matches!(c, Call::SurfaceBo { .. })));
    let mut exec = recording();
    setup(&mut exec);
    let persistent = exec.persistent_bytes();
    let s = window(0, 0);
    assert_eq!(handle(&mut exec, &submit_listing(1, 10, &s, &listing), &s), vec![]);
    assert!(exec.backend().calls.iter().any(|c| matches!(c, Call::SurfaceBo { samples: 4, .. })));
    // The storage goes with its anchor: with it freed, a third 64 MiB BO
    // fits (with only the anchor freed, it would not).
    assert!(exec.persistent_bytes() > persistent);
    let destroy = encode_for(1, &[Command::SurfaceDestroy { surface: WINDOW }]);
    assert_eq!(handle(&mut exec, &submit_listing(1, 11, &destroy, &[]), &destroy), vec![]);
    assert_eq!(exec.handle_record(&bo_destroy(3), &[]), Some(retired(0, 0)));
    assert_eq!(exec.handle_record(&bo_create(7, max, max, ARGB8888), &[]), Some(retired(0, 0)));
    assert_eq!(exec.bos().get(&7).map(|bo| bo.stored), Some(true));
}

#[test]
fn window_depth_counts_against_device_budget_and_ceiling() {
    // Task 7 review M5: a window's depth and stencil storage is device
    // storage like a BO's, at the same rate, against the same budget.
    // Four 4096x4096 BOs spend it (64 MiB each), so a window over two of
    // them has no room for its depth: the context faults ENOMEM, and no
    // depth storage is made.
    let max = kgpu_stream::MAX_SURFACE_DIM;
    let mut exec = recording();
    create(&mut exec, 1);
    for bo in [3, 4, 5, 6] {
        assert_eq!(exec.handle_record(&bo_create(bo, max, max, ARGB8888), &[]), Some(retired(0, 0)));
    }
    let s = window_clear(1, 2);
    let before = exec.backend().calls.len();
    assert_eq!(exec.handle_record(&submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &s),
        Some(completion(CompletionKind::ContextLost, 1, 10, ENOMEM)));
    assert!(!exec.backend().calls[before..].iter().any(|c| matches!(c, Call::SurfaceBo { .. })));
    // With one BO fewer the depth fits, and then a fourth BO does not:
    // it is kept without storage, as a renderer refusal leaves it.
    let mut exec = recording();
    create(&mut exec, 1);
    for bo in [3, 4, 5] {
        assert_eq!(exec.handle_record(&bo_create(bo, max, max, ARGB8888), &[]), Some(retired(0, 0)));
    }
    assert_eq!(handle(&mut exec, &submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &s), vec![]);
    let persistent = exec.persistent_bytes();
    assert_eq!(exec.handle_record(&bo_create(6, max, max, ARGB8888), &[]), Some(retired(0, 0)));
    assert_eq!(exec.bos().get(&6).map(|bo| bo.stored), Some(false));
    // The anchor's destroy frees the depth storage with it: its entry
    // leaves the persistent count, and the budget has room again.
    assert_eq!(exec.handle_record(&bo_destroy(6), &[]), Some(retired(0, 0)));
    assert_eq!(exec.handle_record(&bo_destroy(3), &[]), Some(retired(0, 0)));
    assert!(exec.persistent_bytes() < persistent - TABLE_ENTRY_BYTES, "depth entry released");
    assert_eq!(exec.handle_record(&bo_create(7, max, max, ARGB8888), &[]), Some(retired(0, 0)));
    assert_eq!(exec.handle_record(&bo_create(8, max, max, ARGB8888), &[]), Some(retired(0, 0)));
    assert_eq!(exec.bos().get(&8).map(|bo| bo.stored), Some(true));
    // At the persistent ceiling the depth storage is refused too: one
    // byte short of what the run leaves with it, which is its entry more
    // than the context's tables need.
    let fresh = || {
        let mut exec = recording();
        create(&mut exec, 1);
        with_bos(&mut exec, &[3, 4]);
        exec
    };
    let mut ok = fresh();
    assert_eq!(handle(&mut ok, &submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &s), vec![]);
    let mut exec = fresh();
    exec.set_ceiling(ok.persistent_bytes() - 1);
    assert_eq!(exec.handle_record(&submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &s),
        Some(completion(CompletionKind::ContextLost, 1, 10, ENOMEM)));
}

// --- KMS display records (slice 5 Task 8a) ---

/// A display record of `op` with display sequence `seq`, listing kgpu BOs
/// `bos` READ.
fn display_record(seq: u64, op: wasm_posix_shared::kgpu::DisplayOp, bos: &[u32]) -> Vec<u8> {
    let mut payload = [0u8; wasm_posix_shared::kgpu::DISPLAY_OP_MAX_SIZE];
    let len = op.encode(&mut payload);
    let specs: Vec<BufferSpec<'_>> = bos.iter().map(|&bo| BufferSpec {
        access: KGPU_ACCESS_READ | wasm_posix_shared::kgpu::KGPU_ACCESS_BO, bo, extents: &[],
    }).collect();
    let mut out = vec![0u8; 4096];
    let n = encode_submission(&mut out, &SubmissionHeader { kind: SubmissionKind::Display, context: 0, seqno: seq },
        &[], &specs, &payload[..len]).unwrap();
    out.truncate(n);
    out
}

fn kgpu_scanout(crtc: u32) -> wasm_posix_shared::kgpu::DisplayOp {
    wasm_posix_shared::kgpu::DisplayOp::Scanout {
        crtc, source: wasm_posix_shared::kgpu::ScanoutSource::Kgpu { buffer: 0 }, src: [0, 0, 4, 4], mode: [4, 4],
    }
}

#[test]
fn display_records_apply_in_ring_order() {
    // A display record answers nothing at once: the executor keeps it,
    // and the next vblank applies every record since the last one, in ring
    // order, to its device CRTC state. Presenting is Task 8b.
    use wasm_posix_shared::kgpu::DisplayOp;
    let mut exec = recording();
    with_bos(&mut exec, &[3, 4]);
    let before = exec.backend().calls.len();
    assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[3]), &[]), None);
    assert_eq!(exec.handle_record(&display_record(2, DisplayOp::Gamma { crtc: 1, lut: None }, &[]), &[]), None);
    assert_eq!(exec.handle_record(&display_record(3, kgpu_scanout(1), &[4]), &[]), None);
    assert_eq!(exec.display().scanout, None, "nothing applies before the vblank");
    exec.vblank(1234, [0, 0], true);
    assert_eq!(exec.display().scanout, Some(crate::Scanout::Kgpu(4)), "the later scanout wins");
    assert_eq!(exec.display().gamma, None);
    assert_eq!(exec.handle_record(&display_record(4, DisplayOp::Dark { crtc: 1 }, &[]), &[]), None);
    exec.vblank(1250, [0, 0], true);
    assert_eq!(exec.display().scanout, None);
    assert!(exec.backend().calls[before..].iter().all(|c| matches!(c, Call::Present(_) | Call::GammaUpload { .. })),
        "the presenter's frames are the only backend work (Task 8b)");
    assert!(!exec.device_faulted());
}

#[test]
fn kgpu_cursor_applies_without_fault() {
    // Task 8a review C1: a cursor may be a kgpu BO (a GL-rendered GBM
    // cursor); its entry's KGPU_ACCESS_BO decides the kind. A BO entry
    // must still name a BO the device holds.
    use wasm_posix_shared::kgpu::DisplayOp;
    let cursor = DisplayOp::Cursor { crtc: 1, buffer: 0, width: 64, height: 64, x: 10, y: 20, hot_x: 2, hot_y: 3 };
    let mut exec = recording();
    with_bos(&mut exec, &[5]);
    assert_eq!(exec.handle_record(&display_record(1, cursor, &[5]), &[]), None);
    exec.vblank(100, [0, 0], true);
    assert!(!exec.device_faulted());
    let applied = exec.display().cursor.clone().expect("a cursor");
    assert_eq!(applied.image, crate::Scanout::Kgpu(5));
    assert_eq!((applied.x, applied.y, applied.hot_x, applied.hot_y), (10, 20, 2, 3));

    let mut exec = recording();
    with_bos(&mut exec, &[5]);
    assert_eq!(exec.handle_record(&display_record(1, cursor, &[6]), &[]), None);
    assert!(exec.device_faulted(), "a BO entry naming a BO the device does not hold");
}

#[test]
fn clock_runs_while_told_or_a_record_waits() {
    // Task 8a review M4: the shell's vblank clock runs while the kernel
    // says it needs vblanks, or a received record waits for the vblank
    // that applies it (a Dark that turns the clock off still needs one).
    use wasm_posix_shared::kgpu::DisplayOp;
    let mut exec = recording();
    with_bos(&mut exec, &[3]);
    assert!(!exec.clock_wanted(), "a new executor needs no vblanks");
    assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[3]), &[]), None);
    assert!(exec.clock_wanted(), "a record waits");
    assert_eq!(exec.handle_record(&display_record(2, DisplayOp::Clock { crtc: 1, on: true }, &[]), &[]), None);
    exec.vblank(100, [0, 0], true);
    assert!(exec.clock_wanted(), "told on");
    assert_eq!(exec.handle_record(&display_record(3, DisplayOp::Dark { crtc: 1 }, &[]), &[]), None);
    assert_eq!(exec.handle_record(&display_record(4, DisplayOp::Clock { crtc: 1, on: false }, &[]), &[]), None);
    assert!(exec.clock_wanted(), "the records still wait");
    exec.vblank(116, [0, 0], true);
    assert!(!exec.clock_wanted());
    assert!(!exec.device_faulted());
}

#[test]
fn vblank_reports_highest_applied_seq() {
    let mut exec = recording();
    with_bos(&mut exec, &[3]);
    let vblank = |seqno: u64, time_us: u64| Completion { kind: CompletionKind::Vblank, context: 1, seqno, status: 0, aux: 0, time_us };
    // No record yet: applied 0.
    assert_eq!(exec.vblank(100, [0, 0], true), vblank(0, 100));
    for seq in 1..=3 {
        assert_eq!(exec.handle_record(&display_record(seq, kgpu_scanout(1), &[3]), &[]), None);
    }
    assert_eq!(exec.vblank(116, [0, 0], true), vblank(3, 116));
    assert_eq!(exec.vblank(133, [0, 0], true), vblank(3, 133), "nothing new: the same seq again");
    // A record the kernel could not have sent (out of order, a BO it does
    // not hold, another CRTC) faults the device.
    for (record, why) in [
        (display_record(1, kgpu_scanout(1), &[3]), "seq not after the last"),
        (display_record(4, kgpu_scanout(1), &[9]), "unknown BO"),
        (display_record(4, kgpu_scanout(2), &[3]), "another CRTC"),
        (display_record(4, kgpu_scanout(1), &[]), "scanout buffer not in the table"),
    ] {
        let mut exec = recording();
        with_bos(&mut exec, &[3]);
        assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[3]), &[]), None);
        assert_eq!(exec.handle_record(&record, &[]), None, "{why}");
        assert!(exec.device_faulted(), "{why}");
    }
}


// --- The presenter (slice 5 Task 8b) ---

/// A display record of `op` naming one CPU BO's READ `extents`.
fn display_record_cpu(seq: u64, op: wasm_posix_shared::kgpu::DisplayOp, extents: &[Extent]) -> Vec<u8> {
    let mut payload = [0u8; wasm_posix_shared::kgpu::DISPLAY_OP_MAX_SIZE];
    let len = op.encode(&mut payload);
    let specs = [BufferSpec { access: KGPU_ACCESS_READ, bo: 9, extents }];
    let mut out = vec![0u8; 1 << 16];
    let n = encode_submission(&mut out, &SubmissionHeader { kind: SubmissionKind::Display, context: 0, seqno: seq },
        &[], &specs, &payload[..len]).unwrap();
    out.truncate(n);
    out
}

fn cpu_scanout(fourcc: u32, w: u32, h: u32) -> wasm_posix_shared::kgpu::DisplayOp {
    wasm_posix_shared::kgpu::DisplayOp::Scanout {
        crtc: 1,
        source: wasm_posix_shared::kgpu::ScanoutSource::Cpu { buffer: 0, fourcc, pitch: w * 4, offset: 0 },
        src: [0, 0, w, h],
        mode: [w, h],
    }
}

fn presents(exec: &Executor<RecordingBackend>) -> Vec<crate::backend::Present> {
    exec.backend().calls.iter().filter_map(|c| match c { Call::Present(p) => Some(*p), _ => None }).collect()
}

#[test]
fn presenter_redraws_only_on_change_for_kgpu_bo() {
    // A still kgpu scanout presents once; a run that writes the BO it
    // shows, a flip, or a new display size presents again; a run that
    // writes another BO does not.
    use crate::backend::{Present, PresentSource};
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    with_bos(&mut exec, &[3, 4, 5]);
    assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[4]), &[]), None);
    exec.vblank(100, [0, 0], true);
    let first = Present { source: PresentSource::Kgpu(4), src: [0, 0, 4, 4], mode: [4, 4], cursor: None, gamma: false,
        display: [4, 4], viewport: [0, 0, 4, 4] };
    assert_eq!(presents(&exec), vec![first]);
    for t in 0..3 {
        exec.vblank(116 + t, [0, 0], true);
    }
    assert_eq!(presents(&exec).len(), 1, "nothing changed");
    // A window frame drawn into BO 5: not on screen.
    let s = window_clear(1, 2);
    assert_eq!(handle(&mut exec, &submit_listing(1, 10, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 5)]), &s), vec![]);
    exec.flush();
    exec.vblank(200, [0, 0], true);
    assert_eq!(presents(&exec).len(), 1, "another BO's rendering");
    // Into BO 4, the scanout: present again.
    let s = window_clear(2, 2);
    assert_eq!(handle(&mut exec, &submit_listing(2, 11, &s, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &s), vec![]);
    exec.flush();
    exec.vblank(216, [0, 0], true);
    assert_eq!(presents(&exec).len(), 2, "the scanout's BO was rendered");
    // A flip (to BO 5) and a display size change each present once.
    assert_eq!(exec.handle_record(&display_record(2, kgpu_scanout(1), &[5]), &[]), None);
    exec.vblank(233, [0, 0], true);
    exec.vblank(250, [0, 0], true);
    exec.vblank(266, [8, 6], true);
    exec.vblank(283, [8, 6], true);
    let all = presents(&exec);
    assert_eq!(all.len(), 4);
    assert_eq!(all[2].source, PresentSource::Kgpu(5));
    assert_eq!((all[3].display, all[3].viewport), ([8, 6], [1, 0, 6, 6]), "pillarboxed");
    assert_eq!(exec.frames_presented(), 4);
    assert!(!exec.device_faulted());
}

#[test]
fn sink_not_ready_keeps_the_change_for_later() {
    // Review focus 4: with the last frame unacknowledged nothing is
    // drawn, and the change presents at the first vblank the sink is
    // ready, once.
    let mut exec = recording();
    with_bos(&mut exec, &[4]);
    assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[4]), &[]), None);
    for t in 0..3 {
        exec.vblank(100 + t, [0, 0], false);
    }
    assert!(presents(&exec).is_empty());
    exec.vblank(200, [0, 0], true);
    exec.vblank(216, [0, 0], true);
    assert_eq!(presents(&exec).len(), 1);
}

#[test]
fn scanout_decode_for_every_addfb2_format() {
    // Review I7: each primary-plane fourcc has an upload and an unpack
    // variant, and the variant's reference conversion is
    // `scanout-format.ts`'s `scanoutRgba` (spot values below).
    use crate::scanout::{ScanoutDecode as D, fourcc, reduce10, reduce_half, shader};
    const RGBA8UI: u32 = 0x8d7c;
    const R16UI: u32 = 0x8234;
    const R32UI: u32 = 0x8236;
    const R8: u32 = 0x8229;
    const RG8: u32 = 0x822b;
    const RGBA16UI: u32 = 0x8d76;
    let table = [
        (fourcc::XRGB8888, RGBA8UI, 4, shader::BGRX8), (fourcc::ARGB8888, RGBA8UI, 4, shader::BGRX8),
        (fourcc::XBGR8888, RGBA8UI, 4, shader::RGBX8), (fourcc::ABGR8888, RGBA8UI, 4, shader::RGBX8),
        (fourcc::RGB565, R16UI, 2, shader::RGB565), (fourcc::R8, R8, 1, shader::UNORM), (fourcc::GR88, RG8, 2, shader::UNORM),
        (fourcc::XRGB2101010, R32UI, 4, shader::BGR10), (fourcc::ARGB2101010, R32UI, 4, shader::BGR10),
        (fourcc::XBGR2101010, R32UI, 4, shader::RGB10), (fourcc::ABGR2101010, R32UI, 4, shader::RGB10),
        (fourcc::XBGR16161616F, RGBA16UI, 8, shader::HALF), (fourcc::ABGR16161616F, RGBA16UI, 8, shader::HALF),
    ];
    assert_eq!(table.len(), D::ALL.len());
    for (code, internal, bpp, variant) in table {
        let d = D::from_fourcc(code).unwrap();
        assert_eq!(d.fourcc(), code);
        assert_eq!((d.upload().internal_format, d.bytes_per_pixel(), d.shader()), (internal, bpp, variant), "{code:#x}");
    }
    assert_eq!(D::from_fourcc(0x3231_5559), None, "YUYV is not a primary-plane format");
    // Reference values: XRGB bytes B,G,R; RGB565 bit replication; R8 and
    // GR88 lacking channels 0; 10-bit rounding; halfs clamped, NaN 0.
    assert_eq!(D::Xrgb8888.rgb(&[1, 2, 3, 4]), [3, 2, 1]);
    assert_eq!(D::Abgr8888.rgb(&[1, 2, 3, 4]), [1, 2, 3]);
    assert_eq!(D::Rgb565.rgb(&0xf81fu16.to_le_bytes()), [255, 0, 255]);
    assert_eq!(D::Rgb565.rgb(&0x0400u16.to_le_bytes()), [0, 130, 0]);
    assert_eq!(D::R8.rgb(&[77]), [77, 0, 0]);
    assert_eq!(D::Gr88.rgb(&[5, 6]), [5, 6, 0]);
    assert_eq!((reduce10(0), reduce10(1023), reduce10(512), reduce10(2)), (0, 255, 128, 0));
    let word = (1023u32 << 20) | (512 << 10) | 2;
    assert_eq!(D::Xrgb2101010.rgb(&word.to_le_bytes()), [255, 128, 0]);
    assert_eq!(D::Xbgr2101010.rgb(&word.to_le_bytes()), [0, 128, 255]);
    assert_eq!((reduce_half(0x3c00), reduce_half(0x3800), reduce_half(0xbc00), reduce_half(0x7e00), reduce_half(0x7c00)),
        (255, 128, 0, 0, 255));
    assert!(D::Xbgr16161616f.integer(), "halfs are read as their bits");
}

#[test]
fn reduce_half_bits_matches_reduce_half() {
    // Task 8b review M5: the present shader's integer decode of a half
    // (reduce_half_bits, which the shader mirrors) equals the float
    // reference for every bit pattern: NaNs, infinities, both zeros,
    // subnormals and values past 1.
    use crate::scanout::{reduce_half, reduce_half_bits};
    for bits in 0..=u16::MAX {
        assert_eq!(reduce_half_bits(bits), reduce_half(bits), "{bits:#06x}");
    }
}

#[test]
fn cpu_scanout_never_copies_into_executor_memory() {
    // Review I7: a 3840x2160 CPU plane reaches the backend as the BO's
    // extents, and the executor's heap never holds anything near the
    // plane, not even briefly: the peak is measured, not the net growth,
    // so a copy freed before `vblank` returns still fails (Task 8b review
    // M3).
    use crate::backend::PresentSource;
    let extents: Vec<Extent> = (0..507u64).map(|i| ext(0x10_0000 + i * 0x2_0000, 0x1_0000)).collect();
    let mut exec = recording();
    let record = display_record_cpu(1, cpu_scanout(0x3432_5258, 3840, 2160), &extents);
    let before = counting::allocated();
    counting::reset_peak();
    assert_eq!(exec.handle_record(&record, &[]), None);
    exec.vblank(100, [0, 0], true);
    let peak = counting::peak().saturating_sub(before);
    assert!(peak < 64 * 1024, "the executor's heap peaked {peak} bytes above its start");
    let calls = &exec.backend().calls;
    let upload = calls.iter().find_map(|c| match c { Call::ScanoutUpload { extents, rect, pitch, .. } => Some((extents.len(), *rect, *pitch)), _ => None });
    assert_eq!(upload, Some((507, [0, 0, 3840, 2160], 3840 * 4)));
    assert_eq!(presents(&exec)[0].source, PresentSource::Cpu(crate::scanout::ScanoutDecode::Xrgb8888));
    // A CPU plane presents every vblank (its bytes change without a record).
    exec.vblank(116, [0, 0], true);
    assert_eq!(presents(&exec).len(), 2);
}

/// The bytes the current thread holds allocated (net), and the most it
/// has held since `reset_peak`, for
/// `cpu_scanout_never_copies_into_executor_memory`.
mod counting {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    struct Counting;

    std::thread_local! {
        static NET: Cell<isize> = const { Cell::new(0) };
        static PEAK: Cell<isize> = const { Cell::new(0) };
    }

    fn add(delta: isize) {
        let _ = NET.try_with(|n| {
            n.set(n.get() + delta);
            let _ = PEAK.try_with(|p| p.set(p.get().max(n.get())));
        });
    }

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            add(layout.size() as isize);
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            add(-(layout.size() as isize));
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new: usize) -> *mut u8 {
            // Counted as the new block held beside the old, as a moving
            // realloc does for a moment, then the old block freed.
            add(new as isize);
            add(-(layout.size() as isize));
            unsafe { System.realloc(ptr, layout, new) }
        }
    }

    #[global_allocator]
    static GLOBAL: Counting = Counting;

    pub fn allocated() -> usize {
        NET.with(|n| n.get().max(0) as usize)
    }

    /// Start the peak at what is held now.
    pub fn reset_peak() {
        let now = NET.with(|n| n.get());
        PEAK.with(|p| p.set(now));
    }

    pub fn peak() -> usize {
        PEAK.with(|p| p.get().max(0) as usize)
    }
}

#[test]
fn gamma_lut_upload_on_change_only() {
    use wasm_posix_shared::kgpu::DisplayOp;
    let mut exec = recording();
    with_bos(&mut exec, &[4]);
    let mut lut = [0u16; 768];
    for (i, v) in lut.iter_mut().enumerate() {
        *v = (i as u16).wrapping_mul(311);
    }
    assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[4]), &[]), None);
    assert_eq!(exec.handle_record(&display_record(2, DisplayOp::Gamma { crtc: 1, lut: Some(lut) }, &[]), &[]), None);
    exec.vblank(100, [0, 0], true);
    // A cursor move re-presents, without uploading the LUT again.
    assert_eq!(exec.handle_record(&display_record(3, DisplayOp::Cursor { crtc: 1, buffer: u32::MAX, width: 0,
        height: 0, x: 1, y: 1, hot_x: 0, hot_y: 0 }, &[]), &[]), None);
    exec.vblank(116, [0, 0], true);
    assert_eq!(exec.handle_record(&display_record(4, DisplayOp::Gamma { crtc: 1, lut: None }, &[]), &[]), None);
    exec.vblank(133, [0, 0], true);
    let uploads: Vec<_> = exec.backend().calls.iter().filter_map(|c| match c { Call::GammaUpload { lut } => Some(lut.clone()), _ => None }).collect();
    assert_eq!(uploads, vec![Some(lut.to_vec()), None]);
    let gammas: Vec<bool> = presents(&exec).iter().map(|p| p.gamma).collect();
    assert_eq!(gammas, vec![true, true, false]);
}

#[test]
fn cursor_composited_with_hotspot() {
    // The cursor is composited at its DRM position, which is the image's
    // origin; the hotspot is a hint to virtualized displays and does not
    // move it (cursor-plane.ts). A CPU cursor is uploaded from its
    // extents; a kgpu cursor (Task 8a review C1) is sampled from its BO.
    use crate::backend::{CursorImage, PresentCursor};
    use wasm_posix_shared::kgpu::DisplayOp;
    let cursor = DisplayOp::Cursor { crtc: 1, buffer: 0, width: 64, height: 64, x: 10, y: 20, hot_x: 5, hot_y: 7 };
    let mut exec = recording();
    with_bos(&mut exec, &[4, 6]);
    assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[4]), &[]), None);
    let extents = [ext(0x8000, 64 * 64 * 4)];
    assert_eq!(exec.handle_record(&display_record_cpu(2, cursor, &extents), &[]), None);
    exec.vblank(100, [0, 0], true);
    assert_eq!(presents(&exec)[0].cursor, Some(PresentCursor { image: CursorImage::Cpu, x: 10, y: 20, w: 64, h: 64 }));
    assert!(exec.backend().calls.iter().any(|c| matches!(c, Call::CursorUpload { width: 64, height: 64, extents } if extents.len() == 1)));
    assert_eq!(exec.handle_record(&display_record(3, cursor, &[6]), &[]), None);
    exec.vblank(116, [0, 0], true);
    assert_eq!(presents(&exec)[1].cursor, Some(PresentCursor { image: CursorImage::Kgpu(6), x: 10, y: 20, w: 64, h: 64 }));
}

#[test]
fn presenter_draws_after_the_context_run_is_checked() {
    // G4, review focus 1: the presenter's device run comes after the
    // previous context run's check (released and posted), and is checked
    // itself after its draw.
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[4]);
    assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[4]), &[]), None);
    let a = first_clear(1);
    handle(&mut exec, &submit(1, 10, a.len(), &[]), &a);
    exec.vblank(100, [0, 0], true);
    let b = exec.backend();
    let at = b.calls.iter().position(|c| matches!(c, Call::Present(_))).unwrap();
    assert!(b.checks.contains(&at), "context run checked before the present");
    assert!(b.releases.contains(&at));
    assert!(b.checked.iter().any(|&(n, ok)| n == at && ok));
    assert_eq!(b.checks.last(), Some(&(at + 1)), "device run checked after it");
}

#[test]
fn present_failure_faults_device() {
    // Review I1: a refused present, or a present whose device run fails
    // its check, faults the device, never a context.
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[4]);
    exec.backend_mut().present_result = Err(-(wasm_posix_shared::Errno::ENOMEM as i32));
    assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[4]), &[]), None);
    exec.vblank(100, [0, 0], true);
    assert!(exec.device_faulted());

    let mut exec = recording();
    with_bos(&mut exec, &[4]);
    exec.backend_mut().raise_on = Some(|c| matches!(c, Call::Present(_)).then_some(0x0505));
    assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[4]), &[]), None);
    exec.vblank(100, [0, 0], true);
    assert!(exec.device_faulted());
}

#[test]
fn letterbox_keeps_the_mode_aspect() {
    use crate::backend::letterbox;
    assert_eq!(letterbox([640, 480], [640, 480]), [0, 0, 640, 480]);
    assert_eq!(letterbox([640, 480], [1280, 960]), [0, 0, 1280, 960]);
    assert_eq!(letterbox([640, 480], [1000, 480]), [180, 0, 640, 480], "pillarbox");
    assert_eq!(letterbox([1920, 1080], [1000, 1000]), [0, 218, 1000, 563], "letterbox");
}

// --- Stream version 18 (slice 5 Task 9) ---

#[test]
fn rgb8_pbuffer_surface_has_rgb8_storage() {
    // An RGB8 EGL config's pbuffer: SurfaceCreate's format byte reaches
    // the backend, which allocates RGB8 storage (alpha reads 1).
    let mut exec = recording();
    create(&mut exec, 1);
    let s = stream(1, |e| {
        e.surface_create(1, 4, 4, 24, 0, kgpu_stream::SURFACE_RGB8).unwrap();
        e.surface_create(2, 4, 4, 0, 0, kgpu_stream::SURFACE_RGBA8).unwrap();
    });
    assert_eq!(run(&mut exec, 1, 1, &s), completion(CompletionKind::Retired, 1, 1, 0));
    let rgb: Vec<_> = exec.backend().calls.iter().filter_map(|c| match *c {
        Call::CreateSurface { surface, rgb, .. } => Some((surface, rgb)),
        _ => None,
    }).collect();
    assert_eq!(rgb, vec![(1, true), (2, false)]);
}

/// Source pixel (x, y) of the flip tests: its row in red, its column in
/// green.
fn row_pixel(x: i32, y: i32) -> [u8; 4] {
    [y as u8, x as u8, 0, 255]
}

#[test]
fn flip_copy_tex_image_rows() {
    // glCopyTexImage2D from a window (COPY_FLIP_Y): the image is specified
    // empty, then a flipped blit fills it with destination y reversed.
    let mut exec = recording();
    create(&mut exec, 1);
    let s = stream(1, |e| {
        e.surface_create(1, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(1).unwrap();
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        e.texture_copy(&TextureCopy {
            texture: 5, face: tex::TEXTURE_2D, level: 0, internalformat: tex::RGBA, x: 0, y: 1, width: 4, height: 2,
            flip_y: true,
        }).unwrap();
    });
    assert_eq!(run(&mut exec, 1, 1, &s), completion(CompletionKind::Retired, 1, 1, 0));
    let calls = &exec.backend().calls;
    assert!(calls.iter().all(|c| !matches!(c, Call::TextureCopy { .. })), "WebGL's copy cannot flip");
    let image = calls.iter().find_map(|c| match c { Call::TextureImage { image, .. } => Some(*image), _ => None });
    assert_eq!(image.map(|i| (i.width, i.height, i.internalformat, i.buffer)), Some((4, 2, tex::RGBA, tex::NO_BUFFER)));
    let blit = calls.iter().find_map(|c| match c { Call::TextureBlitSub { copy, .. } => Some(*copy), _ => None }).unwrap();
    assert_eq!((blit.x, blit.y, blit.width, blit.height, blit.xoffset, blit.yoffset, blit.flip_y), (0, 1, 4, 2, 0, 0, true));
}

#[test]
fn flip_copy_tex_sub_image_rows() {
    // glCopyTexSubImage2D from a window into a LUMINANCE image: no blit
    // target, so the rows go through executor memory, reversed: source
    // row y + r lands at destination row yoffset + (height - 1 - r).
    let mut exec = recording();
    create(&mut exec, 1);
    exec.backend_mut().read_pixel = row_pixel;
    let copy = TextureCopySub {
        texture: 5, face: tex::TEXTURE_2D, level: 0, xoffset: 0, yoffset: 1, x: 0, y: 0, width: 2, height: 3,
        format: tex::LUMINANCE, type_: tex::UNSIGNED_BYTE, source_format: tex::RGBA, source_type: tex::UNSIGNED_BYTE,
        flip_y: true,
    };
    let s = stream(1, |e| {
        e.surface_create(1, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(1).unwrap();
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        e.texture_image(&image(5, tex::TEXTURE_2D, 4, 4, tex::NO_BUFFER)).unwrap();
        e.texture_copy_sub(&copy).unwrap();
    });
    assert_eq!(run(&mut exec, 1, 1, &s), completion(CompletionKind::Retired, 1, 1, 0));
    let calls = &exec.backend().calls;
    assert!(calls.iter().all(|c| !matches!(c, Call::TextureCopySub { .. })), "WebGL's copy cannot flip");
    let uploads: Vec<_> = calls.iter().filter_map(|c| match c {
        Call::TextureSubImageBytes { image, src, .. } => Some((image.y, image.height, src.clone())),
        _ => None,
    }).collect();
    // LUMINANCE keeps red: the source row number. Rows 0, 1, 2 land at
    // destination rows 3, 2, 1.
    assert_eq!(uploads, vec![(1, 3, vec![2, 2, 1, 1, 0, 0])]);
}

#[test]
fn faulted_run_after_detach_without_display_record_leaves_front_intact() {
    // Task 9 review M1: the swap's detach itself ends the run. A Wayland
    // commit, or a KMS program that flushes its next frame before it
    // flips, sends no display record between the swap's stream and the
    // next one, and a fault in the next stream must still leave the frame
    // handed over unzeroed.
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3, 4]);
    let frame = stream(1, |e| {
        e.command(&Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 0 }).unwrap();
        e.command(&Command::SurfaceColor { surface: WINDOW, buffer: 2 }).unwrap();
        e.surface_bind(WINDOW).unwrap();
        e.viewport(0, 0, 4, 4).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
        e.command(&Command::SurfaceColor { surface: WINDOW, buffer: kgpu_stream::SURFACE_COLOR_NONE }).unwrap();
    });
    assert_eq!(handle(&mut exec, &submit_listing(1, 10, &frame, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &frame),
        vec![]);
    exec.backend_mut().raise_on = Some(refuse_clears_of_1);
    let next = stream(1, |e| {
        e.surface_bind(0).unwrap();
        e.surface_bind(WINDOW).unwrap();
        e.surface_create(2, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(2).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
    });
    let before = exec.backend().calls.len();
    handle(&mut exec, &submit_listing(1, 11, &next, &[(KGPU_ACCESS_READ, 3)]), &next);
    exec.flush();
    let calls = &exec.backend().calls[before..];
    assert!(calls.iter().any(|c| matches!(c, Call::DestroyContext { context: 1 })), "the run faulted: {calls:?}");
    assert!(calls.iter().all(|c| !matches!(c, Call::ZeroBo { bo: 4 })), "the handed-over front is never zeroed: {calls:?}");
}

#[test]
fn faulted_run_after_swap_leaves_scanned_front_intact() {
    // Ruling F19, Task 8a review M2: a swap's stream ends by detaching the
    // frame it hands over (SurfaceColor NONE), so a later run that binds
    // the window and faults zeroes nothing the display shows.
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3, 4]);
    let frame = stream(1, |e| {
        e.command(&Command::SurfaceBo { surface: WINDOW, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 0 }).unwrap();
        e.command(&Command::SurfaceColor { surface: WINDOW, buffer: 2 }).unwrap();
        e.surface_bind(WINDOW).unwrap();
        e.viewport(0, 0, 4, 4).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
        e.command(&Command::SurfaceColor { surface: WINDOW, buffer: kgpu_stream::SURFACE_COLOR_NONE }).unwrap();
    });
    assert_eq!(handle(&mut exec, &submit_listing(1, 10, &frame, &[(KGPU_ACCESS_READ, 3), (KGPU_ACCESS_WRITE, 4)]), &frame),
        vec![]);
    assert!(exec.backend().calls.iter().any(|c| matches!(c, Call::SurfaceColor { surface: WINDOW, bo: None, .. })));
    // The page flip that hands the frame to the display ends the run.
    let flip = display_record(1, wasm_posix_shared::kgpu::DisplayOp::Clock { crtc: 1, on: true }, &[]);
    assert_eq!(exec.handle_record(&flip, &[]), None);
    // The next run lists only the anchor, binds the window, and faults.
    exec.backend_mut().raise_on = Some(refuse_clears_of_1);
    let next = stream(1, |e| {
        e.surface_bind(0).unwrap();
        e.surface_bind(WINDOW).unwrap();
        e.surface_create(2, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(2).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
    });
    let before = exec.backend().calls.len();
    handle(&mut exec, &submit_listing(1, 11, &next, &[(KGPU_ACCESS_READ, 3)]), &next);
    // The run's check (here, the flush's) finds the refusal and faults
    // the context, which releases it.
    exec.flush();
    let calls = &exec.backend().calls[before..];
    assert!(calls.iter().any(|c| matches!(c, Call::Clear { context: 1, .. })), "{calls:?}");
    assert!(calls.iter().any(|c| matches!(c, Call::DestroyContext { context: 1 })), "the run faulted: {calls:?}");
    assert!(exec.backend().calls[before..].iter().all(|c| !matches!(c, Call::ZeroBo { bo: 4 })),
        "the handed-over front is never zeroed");
}


// EGLImages of GL objects (stream version 19, slice 5 Task 12).

const RGBA8_64: kgpu_stream::ImageDesc =
    kgpu_stream::ImageDesc { width: 64, height: 64, format: tex::RGBA, type_: tex::UNSIGNED_BYTE };

/// A 64x64 RGBA texture `texture` of `target` with level 0 specified.
fn texture_64(texture: u32, target: u32) -> Vec<Command> {
    let faces: Vec<u32> = if target == tex::TEXTURE_2D {
        vec![tex::TEXTURE_2D]
    } else {
        (tex::CUBE_MAP_POSITIVE_X..=tex::CUBE_MAP_NEGATIVE_Z).collect()
    };
    let mut out = vec![Command::TextureCreate { texture, target }];
    for face in faces {
        out.push(Command::TextureImage(kgpu_stream::TextureImage {
            texture, face, level: 0, internalformat: tex::RGBA, width: 64, height: 64, format: tex::RGBA,
            type_: tex::UNSIGNED_BYTE, buffer: tex::NO_BUFFER,
            buffer_offset: 0,
        }));
    }
    out
}

fn image_of_texture(image: u32, texture: u32, face: u32) -> Command {
    Command::ImageCreate(kgpu_stream::ImageCreate {
        image, kind: kgpu_stream::img::TEXTURE, object: texture, face, level: 0, desc: RGBA8_64,
    })
}

fn image_of_renderbuffer(image: u32, renderbuffer: u32, format: u32) -> Command {
    Command::ImageCreate(kgpu_stream::ImageCreate {
        image, kind: kgpu_stream::img::RENDERBUFFER, object: renderbuffer, face: 0, level: 0,
        desc: kgpu_stream::ImageDesc { width: 64, height: 64, format, type_: 0 },
    })
}

/// Contexts 1 and 2, live.
fn two_contexts() -> Executor<RecordingBackend> {
    let mut exec = recording();
    create(&mut exec, 1);
    create(&mut exec, 2);
    exec
}

fn lost(context: u32, seqno: u64, status: i32) -> Completion {
    completion(CompletionKind::ContextLost, context, seqno, status)
}

/// The device key of the first image context `context` made.
fn first_key(exec: &Executor<RecordingBackend>, context: u32) -> u32 {
    exec.backend()
        .calls
        .iter()
        .find_map(|c| match *c {
            Call::ImageCreate { context: c, key, .. } if c == context => Some(key),
            _ => None,
        })
        .expect("an image")
}

#[test]
fn gl_image_aliases_across_contexts_through_the_handshake() {
    // Context 1 makes image 1 of its texture 3 and offers it to context 2;
    // context 2 takes it as its image 5 and makes texture 9 a sibling: the
    // backend shares the one storage (device key) in both.
    let mut exec = two_contexts();
    let mut c1 = texture_64(3, tex::TEXTURE_2D);
    c1.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    c1.push(Command::ImageExport { image: 1, to: 2 });
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &c1)), retired(1, 1));
    let key = first_key(&exec, 1);
    let c2 = [
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
        Command::ImageImport { image: 5, from: 1, source: 1, desc: RGBA8_64 },
        Command::TextureFromImage { texture: 9, image: 5 },
        Command::RenderbufferCreate { renderbuffer: 4 },
        Command::RenderbufferFromImage { renderbuffer: 4, image: 5 },
    ];
    assert_eq!(run(&mut exec, 2, 2, &encode_for(2, &c2)), retired(2, 2));
    let calls = &exec.backend().calls;
    assert!(calls.contains(&Call::TextureFromImage { context: 2, texture: 9, key }), "{calls:?}");
    assert!(calls.contains(&Call::RenderbufferFromImage { context: 2, renderbuffer: 4, key }), "{calls:?}");
    // The offer was taken: a second import of it has nothing to take.
    let again = [
        Command::TextureCreate { texture: 10, target: tex::TEXTURE_2D },
        Command::ImageImport { image: 6, from: 1, source: 1, desc: RGBA8_64 },
        Command::TextureFromImage { texture: 10, image: 6 },
    ];
    assert_eq!(run(&mut exec, 2, 3, &encode_for(2, &again)), retired(2, 3));
    assert!(!exec.backend().calls.contains(&Call::TextureFromImage { context: 2, texture: 10, key }));
}

#[test]
fn import_with_no_matching_offer_is_a_dead_image_and_faults_nothing() {
    // The offer names (from, to, image) exactly: an offer to another
    // context, or of another image, matches nothing. The importer's
    // siblings then get zero storage of the recorded size and format.
    let mut exec = two_contexts();
    create(&mut exec, 3);
    let mut c1 = texture_64(3, tex::TEXTURE_2D);
    c1.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    c1.push(Command::ImageExport { image: 1, to: 3 });
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &c1)), retired(1, 1));
    let c2 = [
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
        Command::ImageImport { image: 5, from: 1, source: 1, desc: RGBA8_64 },
        Command::TextureFromImage { texture: 9, image: 5 },
        Command::ImageImport { image: 6, from: 1, source: 2, desc: RGBA8_64 },
    ];
    assert_eq!(run(&mut exec, 2, 2, &encode_for(2, &c2)), retired(2, 2));
    let calls = &exec.backend().calls;
    assert!(!calls.iter().any(|c| matches!(c, Call::TextureFromImage { context: 2, .. })), "{calls:?}");
    assert!(calls.iter().any(|c| matches!(c, Call::TextureImage { context: 2, image, .. }
        if image.texture == 9 && image.width == 64 && image.buffer == tex::NO_BUFFER)), "{calls:?}");
}

#[test]
fn export_names_another_live_context() {
    let mut exec = two_contexts();
    let mut base = texture_64(3, tex::TEXTURE_2D);
    base.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    let mut exec1 = two_contexts();
    let mut s = base.clone();
    s.push(Command::ImageExport { image: 1, to: 1 });
    assert_eq!(run(&mut exec1, 1, 1, &encode_for(1, &s)), lost(1, 1, EINVAL));
    // An image the context does not name.
    let s = [Command::ImageExport { image: 4, to: 2 }];
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), lost(1, 1, ENOENT));
}

#[test]
fn offers_are_capped_per_offering_context() {
    let mut exec = two_contexts();
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    s.extend((0..kgpu_stream::img::MAX_OFFERS).map(|_| Command::ImageExport { image: 1, to: 2 }));
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let more = [Command::ImageExport { image: 1, to: 2 }];
    assert_eq!(run(&mut exec, 1, 2, &encode_for(1, &more)), lost(1, 2, ENOSPC));
}

#[test]
fn offers_are_purged_when_either_end_goes() {
    // The receiving context is destroyed and its id reused: the new
    // context takes nothing. Then the offering context is destroyed: its
    // offer goes, and with no name left the image lets go of its storage.
    let mut exec = two_contexts();
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    s.push(Command::ImageExport { image: 1, to: 2 });
    s.push(Command::ImageExport { image: 1, to: 2 });
    s.push(Command::ImageRelease { image: 1 });
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let key = first_key(&exec, 1);
    assert!(!exec.backend().calls.contains(&Call::ImageDestroy { key }), "the offers name it");
    exec.answer(&control(SubmissionKind::ContextDestroy, 2), &[]);
    assert!(exec.backend().calls.contains(&Call::ImageDestroy { key }), "no name left");
    create(&mut exec, 2);
    let take = [
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
        Command::ImageImport { image: 5, from: 1, source: 1, desc: RGBA8_64 },
        Command::TextureFromImage { texture: 9, image: 5 },
    ];
    assert_eq!(run(&mut exec, 2, 2, &encode_for(2, &take)), retired(2, 2));
    assert!(!exec.backend().calls.contains(&Call::TextureFromImage { context: 2, texture: 9, key }));
    // The offerer's end.
    let mut exec = two_contexts();
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    s.push(Command::ImageExport { image: 1, to: 2 });
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let key = first_key(&exec, 1);
    exec.answer(&control(SubmissionKind::ContextDestroy, 1), &[]);
    assert!(exec.backend().calls.contains(&Call::ImageDestroy { key }));
    assert_eq!(run(&mut exec, 2, 2, &encode_for(2, &take)), retired(2, 2));
    assert!(!exec.backend().calls.contains(&Call::TextureFromImage { context: 2, texture: 9, key }));
}

#[test]
fn a_faulted_context_s_names_and_offers_go() {
    let mut exec = two_contexts();
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    s.push(Command::ImageExport { image: 1, to: 2 });
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let key = first_key(&exec, 1);
    let bad = [Command::TextureDestroy { texture: 77 }];
    assert_eq!(run(&mut exec, 1, 2, &encode_for(1, &bad)), lost(1, 2, ENOENT));
    assert!(exec.backend().calls.contains(&Call::ImageDestroy { key }));
}

#[test]
fn releasing_the_last_name_destroys_the_image_once() {
    let mut exec = two_contexts();
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let key = first_key(&exec, 1);
    let release = [Command::ImageRelease { image: 1 }];
    assert_eq!(run(&mut exec, 1, 2, &encode_for(1, &release)), retired(1, 2));
    assert_eq!(exec.backend().calls.iter().filter(|c| **c == Call::ImageDestroy { key }).count(), 1);
    assert_eq!(run(&mut exec, 1, 3, &encode_for(1, &release)), lost(1, 3, ENOENT));
}

#[test]
fn image_names_follow_the_table_rules() {
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(0, 3, tex::TEXTURE_2D));
    assert_faults_before_running(&encode_for(7, &s), EINVAL);
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    assert_faults_before_running(&encode_for(7, &s), EEXIST);
    assert_faults_before_running(&encode_for(7, &[image_of_texture(1, 3, tex::TEXTURE_2D)]), ENOENT);
    // A face of the wrong target, a level past the maximum, a pair that is
    // not a texture's.
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::CUBE_MAP_POSITIVE_X));
    assert_faults_before_running(&encode_for(7, &s), EINVAL);
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(Command::ImageCreate(kgpu_stream::ImageCreate {
        image: 1, kind: kgpu_stream::img::TEXTURE, object: 3, face: tex::TEXTURE_2D, level: 0,
        desc: kgpu_stream::ImageDesc { width: 64, height: 64, format: fb::RGBA4, type_: 0 },
    }));
    assert_faults_before_running(&encode_for(7, &s), EINVAL);
    let mut s = vec![Command::RenderbufferCreate { renderbuffer: 4 }];
    s.push(image_of_renderbuffer(1, 4, tex::RGBA));
    assert_faults_before_running(&encode_for(7, &s), EINVAL);
}

#[test]
fn texture_sibling_needs_a_2d_level_0_image() {
    // WebGL 2 has no texture views: a cube face cannot be sampled as a 2D
    // texture (Known gaps). A renderbuffer sibling of it can be.
    let mut exec = two_contexts();
    let mut s = texture_64(3, tex::TEXTURE_CUBE_MAP);
    s.push(image_of_texture(1, 3, tex::CUBE_MAP_POSITIVE_X + 1));
    s.push(Command::RenderbufferCreate { renderbuffer: 4 });
    s.push(Command::RenderbufferFromImage { renderbuffer: 4, image: 1 });
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let tex2d = [
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
        Command::TextureFromImage { texture: 9, image: 1 },
    ];
    assert_eq!(run(&mut exec, 1, 2, &encode_for(1, &tex2d)), lost(1, 2, EINVAL));
}

#[test]
fn luminance_image_has_no_renderbuffer_sibling() {
    let mut exec = two_contexts();
    let lum = kgpu_stream::ImageDesc { width: 8, height: 8, format: tex::LUMINANCE, type_: tex::UNSIGNED_BYTE };
    let s = [
        Command::TextureCreate { texture: 3, target: tex::TEXTURE_2D },
        Command::TextureImage(kgpu_stream::TextureImage {
            texture: 3, face: tex::TEXTURE_2D, level: 0, internalformat: tex::LUMINANCE, width: 8, height: 8,
            format: tex::LUMINANCE, type_: tex::UNSIGNED_BYTE, buffer: tex::NO_BUFFER,
            buffer_offset: 0,
        }),
        Command::ImageCreate(kgpu_stream::ImageCreate {
            image: 1, kind: kgpu_stream::img::TEXTURE, object: 3, face: tex::TEXTURE_2D, level: 0, desc: lum,
        }),
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
        Command::TextureFromImage { texture: 9, image: 1 },
        Command::RenderbufferCreate { renderbuffer: 4 },
        Command::RenderbufferFromImage { renderbuffer: 4, image: 1 },
    ];
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), lost(1, 1, EINVAL));
    assert!(!exec.backend().calls.iter().any(|c| matches!(c, Call::ImageCreate { .. })), "planned, never run");
}

#[test]
fn red_green_and_half_float_objects_make_images() {
    // Stream version 23 (slice 6 Task 8): texture images of every valid
    // pair and renderbuffers of every stored format make images; a
    // half-float RGB source is kept, and a dead half-float import is
    // zeroed, in the format the executor stores it (RGBA16F), as WebGL 2
    // spells it.
    let image = |format, type_| {
        let desc = kgpu_stream::ImageDesc { width: 8, height: 8, format, type_ };
        let mut s = vec![
            Command::TextureCreate { texture: 3, target: tex::TEXTURE_2D },
            Command::TextureImage(kgpu_stream::TextureImage {
                texture: 3, face: tex::TEXTURE_2D, level: 0, internalformat: tex::executor_format(format, type_),
                width: 8, height: 8, format: tex::executor_format(format, type_), type_, buffer: tex::NO_BUFFER,
                buffer_offset: 0,
            }),
        ];
        s.push(Command::ImageCreate(kgpu_stream::ImageCreate {
            image: 1, kind: kgpu_stream::img::TEXTURE, object: 3, face: tex::TEXTURE_2D, level: 0, desc,
        }));
        s
    };
    for (format, type_) in [
        (tex::RED, tex::UNSIGNED_BYTE), (tex::RG, tex::UNSIGNED_BYTE), (tex::RED, tex::HALF_FLOAT_OES),
        (tex::RG, tex::HALF_FLOAT_OES), (tex::RGBA, tex::HALF_FLOAT_OES), (tex::RGB, tex::HALF_FLOAT_OES),
        (tex::LUMINANCE, tex::HALF_FLOAT_OES),
    ] {
        let mut exec = two_contexts();
        assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &image(format, type_))), retired(1, 1), "{format:#x}/{type_:#x}");
    }
    for format in [fb::R8, fb::RG8, fb::R16F, fb::RG16F, fb::RGBA16F] {
        let mut exec = two_contexts();
        let s = [
            Command::RenderbufferCreate { renderbuffer: 4 },
            Command::RenderbufferStorage { renderbuffer: 4, internalformat: format, width: 64, height: 64 },
            image_of_renderbuffer(1, 4, format),
            Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
            Command::TextureFromImage { texture: 9, image: 1 },
        ];
        assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1), "{format:#x}");
    }
    // A kept half-float RGB level: RGBA16F, RGBA, HALF_FLOAT.
    let mut exec = two_contexts();
    let mut s = image(tex::RGB, tex::HALF_FLOAT_OES);
    s.push(Command::TextureOrphan { texture: 3 });
    s.push(Command::TextureKeep(kgpu_stream::TextureKeep {
        texture: 3, face: tex::TEXTURE_2D, level: 0,
        desc: kgpu_stream::ImageDesc { width: 8, height: 8, format: tex::RGB, type_: tex::HALF_FLOAT_OES },
    }));
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let kept = exec.backend().calls.iter().find_map(|c| match *c {
        Call::TextureKeep { keep, internalformat, .. } => Some((internalformat, keep.desc.format, keep.desc.type_)),
        _ => None,
    });
    assert_eq!(kept, Some((fb::RGBA16F, tex::RGBA, tex::HALF_FLOAT)));
    // A kept R8 level: R8, RED, UNSIGNED_BYTE.
    let mut exec = two_contexts();
    let mut s = image(tex::RED, tex::UNSIGNED_BYTE);
    s.push(Command::TextureOrphan { texture: 3 });
    s.push(Command::TextureKeep(kgpu_stream::TextureKeep {
        texture: 3, face: tex::TEXTURE_2D, level: 0,
        desc: kgpu_stream::ImageDesc { width: 8, height: 8, format: tex::RED, type_: tex::UNSIGNED_BYTE },
    }));
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    assert!(exec.backend().calls.iter().any(|c| matches!(*c,
        Call::TextureKeep { internalformat: fb::R8, keep, .. } if keep.desc.format == tex::RED)));
    // A dead import of a half-float luminance image: zero RGBA16F storage.
    let mut exec = two_contexts();
    let lum = kgpu_stream::ImageDesc { width: 8, height: 8, format: tex::LUMINANCE, type_: tex::HALF_FLOAT_OES };
    let s = [
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
        Command::ImageImport { image: 5, from: 1, source: 1, desc: lum },
        Command::TextureFromImage { texture: 9, image: 5 },
    ];
    assert_eq!(run(&mut exec, 2, 1, &encode_for(2, &s)), retired(2, 1));
    assert!(exec.backend().calls.iter().any(|c| matches!(c, Call::TextureImage { context: 2, image, .. }
        if image.texture == 9 && image.internalformat == fb::RGBA16F && image.format == tex::RGBA
            && image.type_ == tex::HALF_FLOAT)), "{:?}", exec.backend().calls);
}

#[test]
fn color_renderbuffer_image_moves_and_is_attached_again() {
    // ImageCreate of an attached color renderbuffer moves its storage into
    // a texture, so the framebuffer point naming it is attached again
    // after the move; GL-object images list nothing.
    let mut exec = two_contexts();
    let s = [
        Command::RenderbufferCreate { renderbuffer: RB_SIBLING },
        Command::RenderbufferStorage { renderbuffer: RB_SIBLING, internalformat: fb::RGBA4, width: 64, height: 64 },
        Command::FramebufferCreate { framebuffer: FRAMEBUFFER },
        attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, RB_SIBLING, fb::RENDERBUFFER),
        image_of_renderbuffer(1, RB_SIBLING, fb::RGBA4),
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
        Command::TextureFromImage { texture: 9, image: 1 },
    ];
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let calls = &exec.backend().calls;
    let at = calls.iter().position(|c| matches!(c, Call::ImageCreate { .. })).unwrap();
    let reattach = Call::FramebufferAttach { context: 1, attach: kgpu_stream::FramebufferAttach {
        framebuffer: FRAMEBUFFER, attachment: fb::COLOR_ATTACHMENT0, kind: fb::RENDERBUFFER, name: RB_SIBLING,
        target: fb::RENDERBUFFER, level: 0 } };
    assert!(calls[at..].contains(&reattach), "{calls:?}");
    assert!(calls.iter().any(|c| matches!(c, Call::TextureFromImage { texture: 9, .. })));
    // A depth renderbuffer stays a renderbuffer: no texture sibling.
    let mut exec = two_contexts();
    let s = [
        Command::RenderbufferCreate { renderbuffer: 4 },
        Command::RenderbufferStorage { renderbuffer: 4, internalformat: fb::DEPTH_COMPONENT16, width: 64, height: 64 },
        image_of_renderbuffer(1, 4, fb::DEPTH_COMPONENT16),
        Command::RenderbufferCreate { renderbuffer: 5 },
        Command::RenderbufferFromImage { renderbuffer: 5, image: 1 },
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
        Command::TextureFromImage { texture: 9, image: 1 },
    ];
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), lost(1, 1, EINVAL));
}

#[test]
fn orphan_applies_to_a_source_and_keeps_follow_it() {
    let keep = |texture, face| Command::TextureKeep(kgpu_stream::TextureKeep {
        texture, face, level: 0, desc: RGBA8_64,
    });
    // Not a source.
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(Command::TextureOrphan { texture: 3 });
    assert_faults_before_running(&encode_for(7, &s), EINVAL);
    // A keep with no orphan before it.
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(keep(3, tex::TEXTURE_2D));
    assert_faults_before_running(&encode_for(7, &s), EINVAL);
    // A cube source attached at a face: orphaning it attaches the face
    // again (with its face target), then the other faces are kept.
    let mut exec = two_contexts();
    let face = tex::CUBE_MAP_POSITIVE_X + 2;
    let mut s = texture_64(3, tex::TEXTURE_CUBE_MAP);
    s.push(image_of_texture(1, 3, tex::CUBE_MAP_POSITIVE_X));
    s.push(Command::FramebufferCreate { framebuffer: FRAMEBUFFER });
    s.push(attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::TEXTURE, 3, face));
    s.push(Command::TextureOrphan { texture: 3 });
    s.extend((tex::CUBE_MAP_POSITIVE_X + 1..=tex::CUBE_MAP_NEGATIVE_Z).map(|f| keep(3, f)));
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let calls = &exec.backend().calls;
    let at = calls.iter().position(|c| matches!(c, Call::TextureOrphan { context: 1, texture: 3 })).unwrap();
    let reattach = Call::FramebufferAttach { context: 1, attach: kgpu_stream::FramebufferAttach {
        framebuffer: FRAMEBUFFER, attachment: fb::COLOR_ATTACHMENT0, kind: fb::TEXTURE, name: 3, target: face,
        level: 0 } };
    assert_eq!(calls[at + 1], reattach, "{calls:?}");
    assert_eq!(calls[at + 2..].iter().filter(|c| matches!(c, Call::TextureKeep { .. })).count(), 5);
    // The orphaned texture is no longer a source.
    let again = [Command::TextureOrphan { texture: 3 }];
    assert_eq!(run(&mut exec, 1, 2, &encode_for(1, &again)), lost(1, 2, EINVAL));
}

#[test]
fn image_sibling_cannot_generate_mipmaps_or_be_a_source() {
    let mut exec = two_contexts();
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    s.push(Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D });
    s.push(Command::TextureFromImage { texture: 9, image: 1 });
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let mip = [Command::GenerateMipmap { texture: 9 }];
    assert_eq!(run(&mut exec, 1, 2, &encode_for(1, &mip)), lost(1, 2, EINVAL));
    let mut exec = two_contexts();
    s.push(image_of_texture(2, 9, tex::TEXTURE_2D));
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), lost(1, 1, EINVAL));
    // A source may make another image, and generate its own mipmaps.
    let mut exec = two_contexts();
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    s.push(image_of_texture(2, 3, tex::TEXTURE_2D));
    s.push(Command::GenerateMipmap { texture: 3 });
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
}

#[test]
fn faulted_run_gl_image_sibling_not_zeroed() {
    // Ruling G4 with GL-object images (Task 12, D5): a framebuffer whose
    // color is a sibling of a GL-object image lists no BO, and a run that
    // renders into it and faults zeroes nothing: the image has no BO, and
    // only its own process can reach it.
    let mut exec = recording();
    create(&mut exec, 1);
    exec.backend_mut().raise_on = Some(refuse_clears_of_1);
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    s.extend([
        Command::RenderbufferCreate { renderbuffer: 4 },
        Command::RenderbufferFromImage { renderbuffer: 4, image: 1 },
        Command::FramebufferCreate { framebuffer: FRAMEBUFFER },
        attach(FRAMEBUFFER, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, 4, fb::RENDERBUFFER),
        Command::FramebufferBind { framebuffer: FRAMEBUFFER },
        Command::Clear { mask: CLEAR_COLOR_BIT },
    ]);
    let s = encode_for(1, &s);
    let done = handle(&mut exec, &submit(1, 10, s.len(), &[]), &s);
    let mut done = done;
    done.extend(end_pump(&mut exec));
    assert!(done.iter().any(|d| d.kind == CompletionKind::ContextLost), "{done:?}");
    assert!(!exec.backend().calls.iter().any(|c| matches!(c, Call::ZeroBo { .. })));
    assert!(exec.faulted_write_bos.iter().all(|(_, bos)| bos.is_empty()), "{:?}", exec.faulted_write_bos);
    // The faulted context's names went with it.
    let key = first_key(&exec, 1);
    assert!(exec.backend().calls.contains(&Call::ImageDestroy { key }));
}

#[test]
fn a_source_stays_one_after_its_image_is_released() {
    // Task 12 review I1: the guest driver keeps an image's source marked
    // after eglDestroyImage (siblings may share its storage), and orphans
    // it when re-specified. The executor's role agrees: ImageRelease
    // leaves the Source role, so the orphan is accepted and the sibling
    // keeps the old storage. A moved color renderbuffer stays a sibling,
    // so a second image of it is refused, as the driver refuses it.
    let mut exec = two_contexts();
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    s.push(Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D });
    s.push(Command::TextureFromImage { texture: 9, image: 1 });
    s.push(Command::ImageRelease { image: 1 });
    assert_eq!(run(&mut exec, 1, 1, &encode_for(1, &s)), retired(1, 1));
    let orphan = [Command::TextureOrphan { texture: 3 }];
    assert_eq!(run(&mut exec, 1, 2, &encode_for(1, &orphan)), retired(1, 2));
    assert!(exec.backend().calls.contains(&Call::TextureOrphan { context: 1, texture: 3 }));
    let s = [
        Command::RenderbufferCreate { renderbuffer: 4 },
        Command::RenderbufferStorage { renderbuffer: 4, internalformat: fb::RGBA4, width: 64, height: 64 },
        image_of_renderbuffer(2, 4, fb::RGBA4),
        Command::ImageRelease { image: 2 },
    ];
    assert_eq!(run(&mut exec, 1, 3, &encode_for(1, &s)), retired(1, 3));
    let again = [image_of_renderbuffer(3, 4, fb::RGBA4)];
    assert_eq!(run(&mut exec, 1, 4, &encode_for(1, &again)), lost(1, 4, EINVAL));
}

#[test]
fn export_to_a_context_that_is_not_live_succeeds_with_no_offer() {
    // Task 12 review I2: the driver exports from a holder to its current
    // context, which may have faulted earlier in the ring. The export
    // must not lose the exporter (one context's fault never faults
    // another): it records no offer and succeeds, for a lost context and
    // for one that does not exist.
    let mut exec = two_contexts();
    let bad = [Command::TextureDestroy { texture: 77 }];
    assert_eq!(run(&mut exec, 2, 1, &encode_for(2, &bad)), lost(2, 1, ENOENT));
    let mut s = texture_64(3, tex::TEXTURE_2D);
    s.push(image_of_texture(1, 3, tex::TEXTURE_2D));
    s.push(Command::ImageExport { image: 1, to: 2 });
    s.push(Command::ImageExport { image: 1, to: 8 });
    assert_eq!(run(&mut exec, 1, 2, &encode_for(1, &s)), retired(1, 2));
    assert!(exec.offers.is_empty(), "{:?}", exec.offers);
    // The image's only name is context 1's: releasing it destroys it at
    // once, with no offer holding a reference.
    let key = first_key(&exec, 1);
    let release = [Command::ImageRelease { image: 1 }];
    assert_eq!(run(&mut exec, 1, 3, &encode_for(1, &release)), retired(1, 3));
    assert!(exec.backend().calls.contains(&Call::ImageDestroy { key }));
    // A context that later takes the id finds no offer: a dead image.
    exec.answer(&control(SubmissionKind::ContextDestroy, 2), &[]);
    create(&mut exec, 2);
    let take = [
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
        Command::ImageImport { image: 5, from: 1, source: 1, desc: RGBA8_64 },
        Command::TextureFromImage { texture: 9, image: 5 },
    ];
    assert_eq!(run(&mut exec, 2, 4, &encode_for(2, &take)), retired(2, 4));
    assert!(!exec.backend().calls.contains(&Call::TextureFromImage { context: 2, texture: 9, key }));
}

#[test]
fn dead_sibling_of_a_source_takes_fresh_storage_first() {
    // Task 12 review M1: a texture that is an image's source becomes a
    // sibling of a dead import (nothing was offered). Its zeros must not
    // land in the image's shared storage: the source moves to fresh
    // storage first (the backend's orphan), then gets the zeros.
    let mut exec = two_contexts();
    let mut s = texture_64(9, tex::TEXTURE_2D);
    s.push(image_of_texture(7, 9, tex::TEXTURE_2D));
    s.push(Command::ImageImport { image: 5, from: 1, source: 1, desc: RGBA8_64 });
    s.push(Command::TextureFromImage { texture: 9, image: 5 });
    assert_eq!(run(&mut exec, 2, 1, &encode_for(2, &s)), retired(2, 1));
    let calls = &exec.backend().calls;
    let orphan = calls.iter().position(|c| *c == Call::TextureOrphan { context: 2, texture: 9 }).expect("orphaned");
    let zeros = calls
        .iter()
        .rposition(|c| matches!(c, Call::TextureImage { context: 2, image, .. } if image.texture == 9))
        .expect("zero storage");
    assert!(orphan < zeros, "{calls:?}");
    // A texture that is no source gets its zeros with no orphan.
    let mut exec = two_contexts();
    let s = [
        Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D },
        Command::ImageImport { image: 5, from: 1, source: 1, desc: RGBA8_64 },
        Command::TextureFromImage { texture: 9, image: 5 },
    ];
    assert_eq!(run(&mut exec, 2, 1, &encode_for(2, &s)), retired(2, 1));
    assert!(!exec.backend().calls.iter().any(|c| matches!(c, Call::TextureOrphan { .. })));
}

// Half-float images (stream version 21, slice 6): GL_OES_texture_half_float,
// its _linear variant and GL_EXT_color_buffer_half_float on WebGL 2 with
// EXT_color_buffer_float.

#[test]
fn half_float_images_reach_webgl_spelled_as_webgl_takes_them() {
    let mut exec = recording();
    create(&mut exec, 7);
    let half = |format: u32, width: i32| TextureImage {
        format,
        internalformat: format,
        type_: tex::HALF_FLOAT_OES,
        ..image(5, tex::TEXTURE_2D, width, 1, tex::NO_BUFFER)
    };
    let sub = TextureSubImage {
        texture: 5, face: tex::TEXTURE_2D, level: 0, x: 0, y: 0, width: 2, height: 1,
        format: tex::RGBA, type_: tex::HALF_FLOAT_OES, buffer: 0, buffer_offset: 0,
    };
    let s = stream(7, |e| {
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        e.texture_image(&half(tex::RGBA, 2)).unwrap();
        e.texture_sub_image(&sub).unwrap();
    });
    // Two RGBA half pixels: 16 bytes.
    let src = [ext(0x3000, 16)];
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 1, 0));
    // WebGL 2 spells the type HALF_FLOAT, and takes RGBA half floats as
    // the sized RGBA16F that EXT_color_buffer_float renders to.
    let webgl = |format: u32, internalformat: u32| TextureImage {
        format,
        internalformat,
        type_: tex::HALF_FLOAT,
        ..image(5, tex::TEXTURE_2D, 2, 1, tex::NO_BUFFER)
    };
    assert_eq!(
        exec.backend().calls[2..],
        [
            Call::TextureImage { context: 7, image: webgl(tex::RGBA, kgpu_stream::fb::RGBA16F), src: None },
            Call::TextureSubImage { context: 7, image: TextureSubImage { type_: tex::HALF_FLOAT, ..sub }, src: src.to_vec() },
        ]
    );
    // Any other half-float image never reaches WebGL 2: the driver expands
    // it to RGBA, and the executor refuses one that is not.
    for format in [tex::RGB, tex::LUMINANCE_ALPHA, tex::LUMINANCE, tex::ALPHA] {
        let s = stream(7, |e| {
            e.texture_create(5, tex::TEXTURE_2D).unwrap();
            e.texture_image(&half(format, 1)).unwrap();
        });
        assert_faults_before_running(&s, EINVAL);
    }
}

#[test]
fn rgba16f_renderbuffers_are_stored() {
    use kgpu_stream::fb;
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[rb_create(2), rb_storage(2, fb::RGBA16F, 4, 4)]);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    assert!(exec.backend().calls.contains(&Call::RenderbufferStorage {
        context: 7, renderbuffer: 2, internalformat: fb::RGBA16F, width: 4, height: 4
    }));
    // RGB16F never reaches the executor (the driver stores it as
    // RGBA16F), so it is refused like any unknown format.
    assert_faults_before_running(&encode(&[rb_create(2), rb_storage(2, 0x881B, 4, 4)]), EINVAL);
}

#[test]
fn float_reads_need_sixteen_bytes_a_pixel() {
    let read = |type_: u32| {
        stream(7, |e| {
            e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
            e.surface_bind(SURFACE).unwrap();
            e.read_pixels(0, 0, 2, 1, type_, 0).unwrap();
        })
    };
    // Two pixels of floats are 32 bytes: 31 are not enough.
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(
        run_with(&mut exec, 1, &read(tex::FLOAT), &[(KGPU_ACCESS_WRITE, &[ext(0x2000, 31)])]),
        completion(CompletionKind::ContextLost, 7, 1, EINVAL)
    );
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(
        run_with(&mut exec, 1, &read(tex::FLOAT), &[(KGPU_ACCESS_WRITE, &[ext(0x2000, 32)])]),
        completion(CompletionKind::Retired, 7, 1, 0)
    );
    assert_eq!(
        exec.backend().calls.last(),
        Some(&Call::ReadPixels { context: 7, x: 0, y: 0, w: 2, h: 1, type_: tex::FLOAT, dst: target(1, 0, 32) })
    );
    // Bytes stay four a pixel.
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(
        run_with(&mut exec, 1, &read(tex::UNSIGNED_BYTE), &[(KGPU_ACCESS_WRITE, &[ext(0x2000, 8)])]),
        completion(CompletionKind::Retired, 7, 1, 0)
    );
}

#[test]
fn renderer_without_ext_color_buffer_float_refuses_contexts() {
    let mut backend = RecordingBackend::new();
    backend.missing_extensions.push("EXT_color_buffer_float");
    let mut exec = Executor::new(backend);
    assert_eq!(create(&mut exec, 7), completion(CompletionKind::ContextLost, 7, 0, ENOTSUP));
    assert_eq!(exec.backend().calls, [Call::CreateContext { context: 7 }, Call::DestroyContext { context: 7 }]);
    // The refusal names the extension, once (half-float review m2).
    create(&mut exec, 8);
    assert_eq!(exec.backend().diags,
        ["kgpu: the renderer lacks the WebGL 2 extension EXT_color_buffer_float, which kgpu requires".to_string()]);
    // A renderer that has it enables it before the first context's work,
    // once.
    let mut exec = recording();
    create(&mut exec, 7);
    create(&mut exec, 8);
    assert_eq!(exec.backend().extensions_enabled, ["EXT_color_buffer_float"]);
}

// GL_EXT_texture_rg (stream version 22, slice 6 Task 4).

#[test]
fn texture_rg_images_are_sized_for_webgl() {
    // RED and RG have no unsized WebGL 2 format: bytes are R8 and RG8,
    // half floats R16F and RG16F, which sample as GLES 2.0 says.
    use kgpu_stream::fb;
    for (format, type_, internal, webgl_type) in [
        (tex::RED, tex::UNSIGNED_BYTE, fb::R8, tex::UNSIGNED_BYTE),
        (tex::RG, tex::UNSIGNED_BYTE, fb::RG8, tex::UNSIGNED_BYTE),
        (tex::RED, tex::HALF_FLOAT_OES, fb::R16F, tex::HALF_FLOAT),
        (tex::RG, tex::HALF_FLOAT_OES, fb::RG16F, tex::HALF_FLOAT),
    ] {
        let mut exec = recording();
        create(&mut exec, 7);
        let im =
            TextureImage { format, internalformat: format, type_, ..image(5, tex::TEXTURE_2D, 2, 1, tex::NO_BUFFER) };
        let s = stream(7, |e| {
            e.texture_create(5, tex::TEXTURE_2D).unwrap();
            e.texture_image(&im).unwrap();
        });
        assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
        let want = TextureImage { internalformat: internal, type_: webgl_type, ..im };
        let call = Call::TextureImage { context: 7, image: want, src: None };
        assert_eq!(exec.backend().calls.last(), Some(&call), "{format:#x}");
    }
    // The four renderbuffer formats are stored as named.
    for format in [fb::R8, fb::RG8, fb::R16F, fb::RG16F] {
        let mut exec = recording();
        create(&mut exec, 7);
        let s = encode(&[rb_create(2), rb_storage(2, format, 4, 4)]);
        assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    }
}

#[test]
fn texture_rg_copies_go_through_memory() {
    // CopyTexImage2D into RG: WebGL 2 copies into no unsized RG image, so
    // the image is specified RG8, then filled from RGBA8 reads.
    let mut exec = recording();
    exec.backend_mut().read_pixel = |_, _| [10, 20, 30, 40];
    create(&mut exec, 7);
    let s = stream(7, |e| {
        e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(SURFACE).unwrap();
        e.texture_create(1, tex::TEXTURE_2D).unwrap();
        e.texture_copy(&TextureCopy {
            texture: 1, face: tex::TEXTURE_2D, level: 0, internalformat: tex::RG, x: 1, y: 1, width: 2, height: 1,
            flip_y: false,
        })
        .unwrap();
    });
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let calls = &exec.backend().calls;
    let empty = TextureImage {
        format: tex::RG, internalformat: kgpu_stream::fb::RG8, type_: tex::UNSIGNED_BYTE,
        ..image(1, tex::TEXTURE_2D, 2, 1, tex::NO_BUFFER)
    };
    let at = calls
        .iter()
        .position(|c| *c == Call::TextureImage { context: 7, image: empty, src: None })
        .expect("RG8 image");
    assert_eq!(calls[at + 1], Call::ReadRgba8 { context: 7, x: 1, y: 1, w: 2, h: 1 });
    let bytes = matches!(&calls[at + 2], Call::TextureSubImageBytes { src, .. } if *src == vec![10, 20, 10, 20]);
    assert!(bytes, "{calls:?}");
    assert!(calls.iter().all(|c| !matches!(c, Call::TextureCopy { .. })));
}

#[test]
fn sized_copies_reach_the_backend_as_one_copy() {
    // OpenGL ES 3.0 copies into sized images (stream version 24): the
    // guest driver has matched the component sizes (ES 3.0.6 §3.8.5), so
    // CopyTexImage2D names the sized format and a sub-copy one Table 3.15
    // pair on both sides, each one platform copy.
    let uint = (tex::RGBA_INTEGER, tex::UNSIGNED_INT);
    let copy = TextureCopy {
        texture: 1, face: tex::TEXTURE_2D, level: 0, internalformat: tex::RGBA8UI, x: 1, y: 1, width: 2, height: 2,
        flip_y: false,
    };
    let sub = sub_copy(uint.0, uint.1, uint, 2, 2);
    let mut exec = recording();
    create(&mut exec, 7);
    let s = stream(7, |e| {
        e.surface_create(SURFACE, 64, 64, 0, 0, 0).unwrap();
        e.surface_bind(SURFACE).unwrap();
        e.texture_create(1, tex::TEXTURE_2D).unwrap();
        e.texture_copy(&copy).unwrap();
        e.texture_copy_sub(&sub).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    assert_eq!(
        exec.backend().calls[4..],
        [Call::TextureCopy { context: 7, copy }, Call::TextureCopySub { context: 7, copy: sub }]
    );

    // From a window, an RG8 image is specified empty as RG bytes and
    // filled through executor memory, rows reversed.
    let mut exec = recording();
    exec.backend_mut().read_pixel = |_, _| [10, 20, 30, 40];
    create(&mut exec, 7);
    let flipped = TextureCopy { internalformat: tex::RG8, flip_y: true, ..copy };
    let s = stream(7, |e| {
        e.surface_create(SURFACE, 4, 4, 0, 0, 0).unwrap();
        e.surface_bind(SURFACE).unwrap();
        e.texture_create(1, tex::TEXTURE_2D).unwrap();
        e.texture_copy(&flipped).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let calls = &exec.backend().calls;
    let empty = TextureImage {
        format: tex::RG, internalformat: tex::RG8, type_: tex::UNSIGNED_BYTE,
        ..image(1, tex::TEXTURE_2D, 2, 2, tex::NO_BUFFER)
    };
    assert!(calls.contains(&Call::TextureImage { context: 7, image: empty, src: None }), "{calls:?}");
    let rg = [10, 20, 10, 20, 10, 20, 10, 20];
    let bytes = calls.iter().any(|c| matches!(c, Call::TextureSubImageBytes { src, .. } if *src == rg));
    assert!(bytes, "{calls:?}");
    assert!(calls.iter().all(|c| !matches!(c, Call::TextureCopy { .. } | Call::TextureCopySub { .. })));

    // Refused: a flipped copy of a format an RGBA8 window does not match,
    // a depth format, an ES 3.0 pair flipped or against another pair.
    let int = (tex::RGBA_INTEGER, tex::INT);
    let float = (tex::RGBA, tex::FLOAT);
    let surface = (tex::RGBA, tex::UNSIGNED_BYTE);
    for bad in [
        Command::TextureCopy(TextureCopy { internalformat: tex::RGBA8UI, flip_y: true, ..copy }),
        Command::TextureCopy(TextureCopy { internalformat: tex::RGB565, flip_y: true, ..copy }),
        Command::TextureCopy(TextureCopy { internalformat: tex::DEPTH_COMPONENT16, ..copy }),
        Command::TextureCopy(TextureCopy { internalformat: 0x1234, ..copy }),
        Command::TextureCopySub(TextureCopySub { flip_y: true, ..sub }),
        Command::TextureCopySub(sub_copy(int.0, int.1, uint, 2, 2)),
        Command::TextureCopySub(sub_copy(float.0, float.1, surface, 2, 2)),
        Command::TextureCopySub(sub_copy(surface.0, surface.1, float, 2, 2)),
    ] {
        let s = stream(7, |e| {
            e.surface_create(SURFACE, 64, 64, 0, 0, 0).unwrap();
            e.surface_bind(SURFACE).unwrap();
            e.texture_create(1, tex::TEXTURE_2D).unwrap();
            e.command(&bad).unwrap();
        });
        let mut exec = recording();
        create(&mut exec, 7);
        assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::ContextLost, 7, 1, EINVAL), "{bad:?}");
    }
    // A version 23 stream, which only a driver without OpenGL ES 3.0
    // writes, names neither, and faults before running.
    for c in [Command::TextureCopy(copy), Command::TextureCopySub(sub)] {
        let mut s = stream(7, |e| {
            e.surface_create(SURFACE, 64, 64, 0, 0, 0).unwrap();
            e.surface_bind(SURFACE).unwrap();
            e.texture_create(1, tex::TEXTURE_2D).unwrap();
            e.command(&c).unwrap();
        });
        s[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
        assert_faults_before_running(&s, EINVAL);
    }
}

#[test]
fn fbo_flip_after_preflushed_next_frame() {
    // wlroots' pattern: one context renders frame A into BO 3 through a framebuffer
    // object whose color is a dma-buf renderbuffer sibling, and flushes
    // (its native fence, with no swap to detach a window frame); it
    // starts frame B in BO 4 and flushes again before the atomic commit's
    // display record flipping A reaches the ring. Both submits share one
    // context run. The display record ends that run with its check, so
    // the flip shows A, and B's writes stay the context's own: nothing is
    // zeroed or faulted.
    use crate::backend::PresentSource;
    let rw = KGPU_ACCESS_READ | KGPU_ACCESS_WRITE;
    let frame = |rb: u32, framebuffer: u32| {
        encode_for(1, &[
            rb_create(rb),
            Command::RenderbufferFromBo { renderbuffer: rb, buffer: 1 },
            Command::FramebufferCreate { framebuffer },
            attach(framebuffer, fb::COLOR_ATTACHMENT0, fb::RENDERBUFFER, rb, fb::RENDERBUFFER),
            Command::FramebufferBind { framebuffer },
            Command::Clear { mask: CLEAR_COLOR_BIT },
        ])
    };
    let mut exec = recording();
    create(&mut exec, 1);
    with_bos(&mut exec, &[3, 4]);
    let (a, b) = (frame(21, 31), frame(22, 32));
    assert_eq!(handle(&mut exec, &submit_listing(1, 10, &a, &[(rw, 3)]), &a), vec![]);
    let checks = exec.backend().checked.len();
    assert_eq!(handle(&mut exec, &submit_listing(1, 11, &b, &[(rw, 4)]), &b), vec![]);
    assert_eq!(exec.backend().checked.len(), checks, "A and B share one open run");
    let before = exec.backend().calls.len();
    assert_eq!(exec.handle_record(&display_record(1, kgpu_scanout(1), &[3]), &[]), None);
    // The display record ended the run, with its one check, which passed.
    assert_eq!(exec.backend().checked.len(), checks + 1, "the display record ended the context run");
    assert_eq!(exec.backend().checked.last().map(|&(_, ok)| ok), Some(true));
    // The flip shows A.
    exec.vblank(100, [0, 0], true);
    let shown: Vec<_> = presents(&exec).iter().map(|p| p.source).collect();
    assert_eq!(shown, vec![PresentSource::Kgpu(3)]);
    // B's writes were neither zeroed nor faulted: both submits retire.
    let done = end_pump(&mut exec);
    assert!(exec.backend().calls[before..].iter().all(|c| !matches!(c, Call::ZeroBo { .. })), "nothing zeroed");
    assert!(done.iter().all(|c| c.kind == CompletionKind::Retired), "{done:?}");
    assert_eq!(done.iter().map(|c| c.seqno).max(), Some(11));
    assert!(!exec.device_faulted());
}

// --- Regression replays (slice 7 Task 11, ruling J8) ---

use crate::replay::{
    ReplayError, ReplayHeader, ReplayRecord, Replayer, decode_record, pack, read_replay, replay_all, write_replay,
    REPLAY_HEADER_SIZE,
};

/// A guest backing whose every byte is nonzero and position-dependent.
fn patterned_guest(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8 + 1).collect()
}

/// The bytes `extents` name in `guest`, in order.
fn bytes_at(guest: &[u8], extents: &[Extent]) -> Vec<u8> {
    extents.iter().flat_map(|e| guest[e.offset as usize..e.offset as usize + e.len as usize].iter().copied()).collect()
}

/// Calls equal up to where their extents point: what they read must be
/// the same bytes.
fn assert_same_calls(a: &[Call], ga: &[u8], b: &[Call], gb: &[u8]) {
    assert_eq!(a.len(), b.len(), "call counts differ:\n{a:?}\n{b:?}");
    for (x, y) in a.iter().zip(b) {
        match (x, y) {
            (Call::TextureImage { context: c1, image: i1, src: s1 }, Call::TextureImage { context: c2, image: i2, src: s2 }) => {
                assert_eq!((c1, i1), (c2, i2));
                assert_eq!(s1.as_deref().map(|s| bytes_at(ga, s)), s2.as_deref().map(|s| bytes_at(gb, s)));
            }
            (Call::ScanoutUpload { extents: e1, decode: d1, rect: r1, pitch: p1, offset: o1 },
                Call::ScanoutUpload { extents: e2, decode: d2, rect: r2, pitch: p2, offset: o2 }) => {
                assert_eq!((d1, r1, p1, o1), (d2, r2, p2, o2));
                assert_eq!(bytes_at(ga, e1), bytes_at(gb, e2));
            }
            _ => assert_eq!(x, y),
        }
    }
}

/// Capture a short session on the recording backend: a context, a texture
/// uploaded twice from the same unchanged bytes, a CPU scanout presented
/// at two vblanks with the plane changed between them. Returns the
/// capture, the calls the backend saw (from the session's start) and the
/// guest backing as the last vblank left it.
fn captured_session() -> (Vec<u8>, Vec<Call>, Vec<u8>) {
    let mut exec = recording();
    exec.backend_mut().guest = patterned_guest(0x30000);
    exec.capture_start();
    assert_eq!(exec.handle(&control(SubmissionKind::ContextCreate, 7), &[]),
        vec![completion(CompletionKind::ContextReady, 7, 0, 0)]);
    let src = [ext(0x3000, 40), ext(0x9000, 64)];
    let first = stream(7, |e| {
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        e.texture_image(&image(5, tex::TEXTURE_2D, 3, 5, 0)).unwrap();
    });
    let again = stream(7, |e| e.texture_image(&image(5, tex::TEXTURE_2D, 3, 5, 0)).unwrap());
    for (seqno, s) in [(1, &first), (2, &again)] {
        assert_eq!(exec.handle(&submit(7, seqno, s.len(), &[(KGPU_ACCESS_READ, &src)]), s), vec![]);
        exec.flush();
        exec.poll(64);
    }
    let plane = [ext(0x20000, 64)];
    exec.handle(&display_record_cpu(1, cpu_scanout(crate::scanout::fourcc::XRGB8888, 4, 4), &plane), &[]);
    exec.vblank(100, [0, 0], true);
    // The plane changes; a CPU scanout is read again at each vblank.
    exec.backend_mut().guest[0x20010] ^= 0xff;
    exec.vblank(116, [0, 0], true);
    assert_eq!(exec.frames_presented(), 2);
    // Work after the named present is not part of the replay.
    exec.handle(&control(SubmissionKind::ContextDestroy, 7), &[]);
    exec.capture_end();
    let capture = exec.backend().capture.clone();
    let calls = exec.backend().calls.clone();
    let guest = exec.backend().guest.clone();
    (capture, calls, guest)
}

#[test]
fn replay_roundtrip() {
    let header = ReplayHeader { present: 3, backing: 4096, compact: true, program_sha256: [9; 32], ..ReplayHeader::current() };
    let completions = [0x11u8; 32];
    let records = [
        ReplayRecord::Data { at: 16, bytes: &[1, 2, 3] },
        ReplayRecord::Handle { record: &[4; 36], stream: &[5; 7], completions: &completions },
        ReplayRecord::Flush,
        ReplayRecord::Poll { max: 64 },
        ReplayRecord::Vblank { time_us: 1 << 40, display: [640, 480], sink_ready: true },
        ReplayRecord::Present { frame: 3 },
        ReplayRecord::End { frame: 3 },
    ];
    let mut bytes = Vec::new();
    write_replay(&header, &records, &mut bytes).unwrap();
    let replay = read_replay(&bytes).unwrap();
    assert_eq!(replay.header, header);
    assert_eq!(replay.records, records);
    // Every prefix is a partial record, never a different one.
    let first = &bytes[REPLAY_HEADER_SIZE..];
    for cut in 0..20 {
        assert_eq!(decode_record(&first[..cut]).unwrap(), None);
    }
}

#[test]
fn replay_capture_packs_and_replays_to_the_same_calls() {
    let (capture, calls, guest) = captured_session();
    let replay = pack(&capture, [7; 32]).unwrap();
    let packed = read_replay(&replay).unwrap();
    assert!(packed.header.compact);
    assert_eq!(packed.header.present, 2);
    assert_eq!(packed.header.program_sha256, [7; 32]);
    // The compact backing holds the two upload ranges and the plane, and a
    // scratch range for the stream extents nothing read.
    let stream_len = packed.records.iter().find_map(|r| match r {
        ReplayRecord::Handle { stream, .. } if !stream.is_empty() => Some(stream.len() as u64),
        _ => None,
    }).unwrap();
    assert_eq!(packed.header.backing, 40 + 64 + 64 + stream_len);
    // The second upload of unchanged bytes adds no data; the changed plane
    // adds only its changed byte.
    let data: Vec<usize> = packed.records.iter().filter_map(|r| match r {
        ReplayRecord::Data { bytes, .. } => Some(bytes.len()),
        _ => None,
    }).collect();
    assert_eq!(data, vec![40, 64, 64, 1]);
    // The replay ends on the named present: the destroy after it is gone.
    assert_eq!(packed.records.last(), Some(&ReplayRecord::End { frame: 2 }));
    assert!(!packed.records.iter().any(|r| matches!(r, ReplayRecord::Handle { record, .. }
        if decode_submission(record).unwrap().header.kind == SubmissionKind::ContextDestroy)));

    let mut exec = recording();
    assert_eq!(replay_all(&mut exec, &replay), Ok(2));
    let until_present = calls.iter().rposition(|c| matches!(c, Call::Present(_))).unwrap() + 1;
    // The first vblank read the plane before it changed; compare it with
    // the bytes it had then.
    let mut before = guest.clone();
    before[0x20010] ^= 0xff;
    let first_upload = calls.iter().position(|c| matches!(c, Call::ScanoutUpload { .. })).unwrap();
    let replayed = &exec.backend().calls;
    let replayed_first = replayed.iter().position(|c| matches!(c, Call::ScanoutUpload { .. })).unwrap();
    assert_eq!(first_upload, replayed_first);
    // The replay's backing ends as the capture's last reads left it.
    let mut replay_guest_first = exec.backend().guest.clone();
    if let Call::ScanoutUpload { extents, .. } = &replayed[replayed_first] {
        let at = extents[0].offset as usize + 0x10;
        replay_guest_first[at] ^= 0xff;
    }
    assert_same_calls(&calls[..=first_upload], &before, &replayed[..=replayed_first], &replay_guest_first);
    assert_same_calls(&calls[first_upload + 1..until_present], &guest, &replayed[replayed_first + 1..], &exec.backend().guest);
}

#[test]
fn replay_version_mismatch_fails_loudly() {
    let (capture, _, _) = captured_session();
    let mut replay = pack(&capture, [0; 32]).unwrap();
    let old = kgpu_stream::KGPU_STREAM_MIN_VERSION - 1;
    replay[10..12].copy_from_slice(&old.to_le_bytes());
    let message = format!(
        "replay recorded at stream version {old}; this executor is {}; re-record with `scripts/record-kgpu-replays.sh`",
        kgpu_stream::KGPU_STREAM_VERSION
    );
    let err = read_replay(&replay).unwrap_err();
    assert!(matches!(err, ReplayError::Version { what: "stream", .. }));
    assert_eq!(format!("{err}"), message);
    // The driver refuses before anything runs.
    let mut exec = recording();
    assert_eq!(replay_all(&mut exec, &replay).unwrap_err().0, message);
    assert!(exec.backend().calls.is_empty());
    // The shell interface is named the same way.
    let mut replay = pack(&capture, [0; 32]).unwrap();
    replay[14..16].copy_from_slice(&(GE_INTERFACE_VERSION as u16 + 1).to_le_bytes());
    assert!(format!("{}", read_replay(&replay).unwrap_err()).starts_with("replay recorded at GPU worker shell interface version"));
}

#[test]
fn replay_without_named_present_fails() {
    let (capture, _, _) = captured_session();
    // A capture with no End (the worker died, or the capture was never
    // stopped) cannot be packed.
    let end = capture.len() - 16;
    assert_eq!(decode_record(&capture[end..]).unwrap().unwrap().0, ReplayRecord::End { frame: 2 });
    assert_eq!(pack(&capture[..end], [0; 32]), Err(ReplayError::NoPresent { frame: 0 }));
    // An End naming a frame the capture never drew.
    let mut later = capture.clone();
    later[end + 8..end + 16].copy_from_slice(&3u64.to_le_bytes());
    assert_eq!(pack(&later, [0; 32]), Err(ReplayError::NoPresent { frame: 3 }));
    // A replay cut before its End fails, naming the present it missed.
    let replay = pack(&capture, [0; 32]).unwrap();
    let cut = &replay[..replay.len() - 16];
    let mut exec = recording();
    let err = replay_all(&mut exec, cut).unwrap_err().0;
    assert!(err.contains("before its named present (frame 2)"), "{err}");
    // A raw capture is not a replay.
    let mut exec = recording();
    assert_eq!(replay_all(&mut exec, &capture).unwrap_err(), ReplayError::NotCompact.into());
}

#[test]
fn replay_fails_when_a_record_answers_otherwise() {
    // A renderer that refuses the context the capture's renderer accepted:
    // the replay names the record and both answers instead of drawing.
    let (capture, _, _) = captured_session();
    let replay = pack(&capture, [0; 32]).unwrap();
    let mut exec = recording();
    exec.backend_mut().create_context_result = Err(ENODEV);
    let err = replay_all(&mut exec, &replay).unwrap_err().0;
    assert!(err.starts_with("replay record ") && err.contains("ContextLost") && err.contains("ContextReady"), "{err}");
    // A replay fed in small pieces reaches the same end.
    let mut exec = recording();
    let mut replayer = Replayer::new();
    let mut frames = Vec::new();
    for piece in replay.chunks(7) {
        let mut step = replayer.feed(&mut exec, piece).unwrap();
        while let crate::replay::Step::Frame(f) = step {
            frames.push(f);
            step = replayer.feed(&mut exec, &[]).unwrap();
        }
    }
    assert_eq!(frames, vec![1, 2]);
    assert_eq!(replayer.finish(), Ok(2));
}

// OpenGL ES 3.0's image specifications (stream version 24).

fn tex_image(texture: u32, target: u32, internalformat: u32, format: u32, type_: u32, buffer: u32) -> TexImage {
    TexImage {
        texture, target, level: 0, internalformat, width: 2, height: 2, depth: 1, format, type_, buffer,
        buffer_offset: 0,
    }
}

#[test]
fn es3_images_reach_the_backend_as_named() {
    // WebGL 2 takes every Table 3.2 row as it is: the sized internal
    // format, the pair and the type reach the backend unchanged, with
    // exactly the tight bytes of the image.
    let src = [ext(0x3000, 256)];
    for &(internalformat, format, type_, bytes) in &tex::SIZED_PAIRS {
        if !tex::webgl_takes_data(type_) {
            continue;
        }
        let mut exec = recording();
        create(&mut exec, 7);
        let image = tex_image(5, tex::CUBE_MAP_POSITIVE_X + 2, internalformat, format, type_, 0);
        let sub = TexSubImage {
            texture: 5, target: tex::CUBE_MAP_POSITIVE_X + 2, level: 0, x: 1, y: 0, z: 0, width: 1, height: 2, depth: 1,
            format, type_, buffer: 0, buffer_offset: 4,
        };
        let s = stream(7, |e| {
            e.texture_create(5, tex::TEXTURE_CUBE_MAP).unwrap();
            e.command(&Command::TexImage(image)).unwrap();
            e.command(&Command::TexSubImage(sub)).unwrap();
        });
        assert_eq!(
            run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]),
            completion(CompletionKind::Retired, 7, 1, 0),
            "{internalformat:#x}"
        );
        let face = tex::CUBE_MAP_POSITIVE_X + 2;
        let want = TextureImage {
            texture: 5, face, level: 0, internalformat, width: 2, height: 2, format, type_, buffer: 0,
            buffer_offset: 0,
        };
        let want_sub = TextureSubImage {
            texture: 5, face, level: 0, x: 1, y: 0, width: 1, height: 2, format, type_, buffer: 0, buffer_offset: 4,
        };
        assert_eq!(
            exec.backend().calls[2..],
            [
                Call::TextureImage { context: 7, image: want, src: Some(vec![ext(0x3000, 4 * bytes)]) },
                Call::TextureSubImage { context: 7, image: want_sub, src: vec![ext(0x3004, 2 * bytes)] },
            ],
            "{internalformat:#x}"
        );
    }
    // Table 3.3's unsized rows too, and an image without data.
    let mut exec = recording();
    create(&mut exec, 7);
    let image = tex_image(5, tex::TEXTURE_2D, tex::LUMINANCE, tex::LUMINANCE, tex::UNSIGNED_BYTE, tex::NO_BUFFER);
    let s = stream(7, |e| {
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        e.command(&Command::TexImage(image)).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let want = TextureImage {
        texture: 5, face: tex::TEXTURE_2D, level: 0, internalformat: tex::LUMINANCE, width: 2, height: 2,
        format: tex::LUMINANCE, type_: tex::UNSIGNED_BYTE, buffer: tex::NO_BUFFER, buffer_offset: 0,
    };
    assert_eq!(exec.backend().calls.last(), Some(&Call::TextureImage { context: 7, image: want, src: None }));
}

#[test]
fn es3_images_outside_the_tables_fault() {
    let none = tex::NO_BUFFER;
    let faults = |command: Command, target: u32| {
        let s = stream(7, |e| {
            e.texture_create(5, target).unwrap();
            e.command(&command).unwrap();
        });
        assert_faults_before_running(&s, EINVAL);
    };
    let rgba8 = tex_image(5, tex::TEXTURE_2D, tex::RGBA8, tex::RGBA, tex::UNSIGNED_BYTE, none);
    let image = |t: TexImage| Command::TexImage(t);
    // A combination of neither table, an unsized format with another
    // format, and an unsized one with an ES 3.0 type.
    faults(image(TexImage { type_: tex::FLOAT, ..rgba8 }), tex::TEXTURE_2D);
    faults(image(TexImage { internalformat: tex::RGB, ..rgba8 }), tex::TEXTURE_2D);
    faults(image(TexImage { internalformat: tex::RGBA, type_: tex::FLOAT, ..rgba8 }), tex::TEXTURE_2D);
    faults(image(TexImage { internalformat: 0, ..rgba8 }), tex::TEXTURE_2D);
    // A 2D image or a cube face has depth 1; sizes, levels and faces
    // follow TextureImage's rules.
    faults(image(TexImage { depth: 2, ..rgba8 }), tex::TEXTURE_2D);
    faults(image(TexImage { depth: 0, ..rgba8 }), tex::TEXTURE_2D);
    faults(image(TexImage { width: -1, ..rgba8 }), tex::TEXTURE_2D);
    faults(image(TexImage { level: 13, ..rgba8 }), tex::TEXTURE_2D);
    faults(image(TexImage { target: tex::CUBE_MAP_POSITIVE_X, width: 4, ..rgba8 }), tex::TEXTURE_CUBE_MAP);
    faults(image(rgba8), tex::TEXTURE_CUBE_MAP);
    // A depth and stencil image is no 3D image (ES 3.0.6 §3.8.3).
    let d32f = TexImage {
        target: tex::TEXTURE_3D,
        internalformat: tex::DEPTH32F_STENCIL8,
        format: tex::DEPTH_STENCIL,
        type_: tex::FLOAT_32_UNSIGNED_INT_24_8_REV,
        ..rgba8
    };
    faults(image(d32f), tex::TEXTURE_3D);
    let src = [ext(0x3000, 64)];

    let sub = TexSubImage {
        texture: 5, target: tex::TEXTURE_2D, level: 0, x: 0, y: 0, z: 0, width: 1, height: 1, depth: 1,
        format: tex::RGBA, type_: tex::FLOAT, buffer: 0, buffer_offset: 0,
    };
    let sub_faults = |t: TexSubImage| {
        let s = stream(7, |e| {
            e.texture_create(5, tex::TEXTURE_2D).unwrap();
            e.command(&Command::TexSubImage(t)).unwrap();
        });
        let mut exec = recording();
        create(&mut exec, 7);
        assert_eq!(
            run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]),
            completion(CompletionKind::ContextLost, 7, 1, EINVAL),
            "{t:?}"
        );
    };
    sub_faults(TexSubImage { format: tex::RGB_INTEGER, type_: tex::UNSIGNED_INT_2_10_10_10_REV, ..sub });
    sub_faults(TexSubImage { z: 1, ..sub });
    sub_faults(TexSubImage { depth: 2, ..sub });
    sub_faults(TexSubImage { x: -1, ..sub });
    // Its source must hold the region's tight bytes.
    sub_faults(TexSubImage { width: 5, ..sub });
    let texels = TexSubImage { format: tex::DEPTH_STENCIL, type_: tex::FLOAT_32_UNSIGNED_INT_24_8_REV, ..sub };
    sub_faults(TexSubImage { width: 9, ..texels });
}

/// A `FLOAT_32_UNSIGNED_INT_24_8_REV` texel: `depth`, then `word`, whose
/// low byte is the stencil index (ES 3.0.6 Table 3.5).
fn ds_texel(depth: f32, word: u32) -> [u8; 8] {
    let mut t = [0; 8];
    t[..4].copy_from_slice(&depth.to_le_bytes());
    t[4..].copy_from_slice(&word.to_le_bytes());
    t
}

/// Every `DepthStencilSubImage` call, and every image specification
/// before it, from `calls`.
fn depth_stencil_calls(calls: &[Call]) -> Vec<Call> {
    calls
        .iter()
        .filter(|c| {
            matches!(c, Call::DepthStencilSubImage { .. } | Call::TextureImage { .. } | Call::TexImage3d { .. })
        })
        .cloned()
        .collect()
}

#[test]
fn depth_stencil_texels_are_split_and_drawn() {
    // WebGL 2 takes no data of FLOAT_32_UNSIGNED_INT_24_8_REV: the image
    // is specified empty, and the texels are split into their depth,
    // clamped to [0, 1] (a NaN is 0), and the second word's low byte,
    // then drawn into the region.
    let f32_248 = tex::FLOAT_32_UNSIGNED_INT_24_8_REV;
    let texels: Vec<[u8; 8]> = vec![
        ds_texel(0.25, 0xFFFF_FF05),
        ds_texel(-1.0, 0x80),
        ds_texel(2.0, 0xAB),
        ds_texel(f32::NAN, 0x1FF),
        ds_texel(0.5, 0x7),
        ds_texel(1.0, 0),
    ];
    let mut exec = recording();
    create(&mut exec, 7);
    let guest = &mut exec.backend_mut().guest;
    guest.resize(0x4000, 0);
    for (i, t) in texels.iter().enumerate() {
        guest[0x3000 + 8 * i..0x3008 + 8 * i].copy_from_slice(t);
    }
    let image = tex_image(5, tex::TEXTURE_2D, tex::DEPTH32F_STENCIL8, tex::DEPTH_STENCIL, f32_248, 0);
    // One column of two texels, the last two of the entry.
    let sub = TexSubImage {
        texture: 5, target: tex::TEXTURE_2D, level: 0, x: 1, y: 0, z: 0, width: 1, height: 2, depth: 1,
        format: tex::DEPTH_STENCIL, type_: f32_248, buffer: 0, buffer_offset: 32,
    };
    let s = stream(7, |e| {
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        e.command(&Command::TexImage(image)).unwrap();
        e.command(&Command::TexSubImage(sub)).unwrap();
    });
    let src = [ext(0x3000, 48)];
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 1, 0));
    let empty = TextureImage {
        texture: 5, face: tex::TEXTURE_2D, level: 0, internalformat: tex::DEPTH32F_STENCIL8, width: 2, height: 2,
        format: tex::DEPTH_STENCIL, type_: f32_248, buffer: tex::NO_BUFFER, buffer_offset: 0,
    };
    let region = DepthStencilRegion {
        texture: 5, target: tex::TEXTURE_2D, level: 0, x: 0, y: 0, layer: 0, width: 2, height: 2,
    };
    assert_eq!(depth_stencil_calls(&exec.backend().calls), [
        Call::TextureImage { context: 7, image: empty, src: None },
        Call::DepthStencilSubImage {
            context: 7,
            region,
            depth: vec![0.25, 0.0, 1.0, 0.0],
            stencil: vec![0x05, 0x80, 0xAB, 0xFF],
        },
        Call::DepthStencilSubImage {
            context: 7,
            region: DepthStencilRegion { x: 1, width: 1, ..region },
            depth: vec![0.5, 1.0],
            stencil: vec![0x7, 0],
        },
    ]);
}

#[test]
fn depth_stencil_texels_of_array_images_are_drawn_layer_by_layer() {
    let f32_248 = tex::FLOAT_32_UNSIGNED_INT_24_8_REV;
    let mut exec = recording();
    create(&mut exec, 7);
    let guest = &mut exec.backend_mut().guest;
    guest.resize(0x4000, 0);
    for i in 0..3 {
        guest[0x3000 + 8 * i..0x3008 + 8 * i].copy_from_slice(&ds_texel(0.125 * i as f32, 10 + i as u32));
    }
    let array = tex::TEXTURE_2D_ARRAY;
    let image = TexImage {
        width: 1, height: 1, depth: 2, ..tex_image(5, array, tex::DEPTH32F_STENCIL8, tex::DEPTH_STENCIL, f32_248, 0)
    };
    let sub = TexSubImage {
        texture: 5, target: array, level: 0, x: 0, y: 0, z: 1, width: 1, height: 1, depth: 1,
        format: tex::DEPTH_STENCIL, type_: f32_248, buffer: 0, buffer_offset: 16,
    };
    let s = stream(7, |e| {
        e.texture_create(5, array).unwrap();
        e.command(&Command::TexImage(image)).unwrap();
        e.command(&Command::TexSubImage(sub)).unwrap();
    });
    let src = [ext(0x3000, 24)];
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 1, 0));
    let layer = |layer, depth: f32, stencil: u8| Call::DepthStencilSubImage {
        context: 7,
        region: DepthStencilRegion { texture: 5, target: array, level: 0, x: 0, y: 0, layer, width: 1, height: 1 },
        depth: vec![depth],
        stencil: vec![stencil],
    };
    let empty = TexImage { buffer: tex::NO_BUFFER, ..image };
    assert_eq!(depth_stencil_calls(&exec.backend().calls), [
        Call::TexImage3d { context: 7, image: empty, src: None },
        layer(0, 0.0, 10),
        layer(1, 0.125, 11),
        layer(1, 0.25, 12),
    ]);
}

#[test]
fn large_depth_stencil_uploads_are_split_in_chunks() {
    // `COPY_CHUNK_BYTES` of texels at a time: rows of 4096 texels (32 KiB)
    // go 8 at a time, so 10 rows are two draws.
    let f32_248 = tex::FLOAT_32_UNSIGNED_INT_24_8_REV;
    let (width, height) = (4096usize, 10usize);
    let mut exec = recording();
    create(&mut exec, 7);
    let guest = &mut exec.backend_mut().guest;
    guest.resize(width * height * 8, 0);
    for (i, t) in guest.chunks_exact_mut(8).enumerate() {
        t.copy_from_slice(&ds_texel(0.0, i as u32));
    }
    let sub = TexSubImage {
        texture: 5, target: tex::TEXTURE_2D, level: 0, x: 0, y: 0, z: 0, width: width as i32,
        height: height as i32, depth: 1, format: tex::DEPTH_STENCIL, type_: f32_248, buffer: 0, buffer_offset: 0,
    };
    let s = stream(7, |e| {
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        e.command(&Command::TexSubImage(sub)).unwrap();
    });
    let src = [ext(0, (width * height * 8) as u32)];
    assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(CompletionKind::Retired, 7, 1, 0));
    let calls = depth_stencil_calls(&exec.backend().calls);
    let chunks: Vec<(i32, i32, usize, u8)> = calls
        .iter()
        .map(|c| match c {
            Call::DepthStencilSubImage { region, depth, stencil, .. } => {
                assert_eq!(depth.len(), stencil.len());
                (region.y, region.height, depth.len(), stencil[width])
            }
            other => panic!("{other:?}"),
        })
        .collect();
    // Each chunk's second row starts at texel `width` of the chunk.
    assert_eq!(chunks, [(0, 8, 8 * width, width as u8), (8, 2, 2 * width, (9 * width) as u8)]);
}

#[test]
fn a_depth_stencil_image_the_platform_cannot_attach_faults() {
    let f32_248 = tex::FLOAT_32_UNSIGNED_INT_24_8_REV;
    let mut exec = recording();
    create(&mut exec, 7);
    exec.backend_mut().guest.resize(0x4000, 0);
    exec.backend_mut().depth_stencil_result = Err(ENOTSUP);
    let image = tex_image(5, tex::TEXTURE_2D, tex::DEPTH32F_STENCIL8, tex::DEPTH_STENCIL, f32_248, 0);
    let s = stream(7, |e| {
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        e.command(&Command::TexImage(image)).unwrap();
    });
    let src = [ext(0x3000, 32)];
    assert_eq!(
        run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]),
        completion(CompletionKind::ContextLost, 7, 1, ENOTSUP)
    );
}

fn volume_image(target: u32, width: i32, height: i32, depth: i32, buffer: u32) -> TexImage {
    TexImage {
        texture: 5, target, level: 0, internalformat: tex::RGBA8, width, height, depth, format: tex::RGBA,
        type_: tex::UNSIGNED_BYTE, buffer, buffer_offset: 0,
    }
}

#[test]
fn volume_images_reach_the_backend_3d_calls() {
    // A 3D or 2D array image and a region of its images reach the
    // backend's 3D calls with exactly their tight bytes, every image in
    // turn; a 2D image still reaches the 2D calls.
    let src = [ext(0x3000, 256)];
    for target in [tex::TEXTURE_3D, tex::TEXTURE_2D_ARRAY] {
        let image = volume_image(target, 2, 2, 3, 0);
        let sub = TexSubImage {
            texture: 5, target, level: 0, x: 1, y: 0, z: 1, width: 1, height: 2, depth: 2, format: tex::RGBA,
            type_: tex::UNSIGNED_BYTE, buffer: 0, buffer_offset: 8,
        };
        let s = stream(7, |e| {
            e.texture_create(5, target).unwrap();
            e.command(&Command::TexImage(image)).unwrap();
            e.command(&Command::TexSubImage(sub)).unwrap();
            e.command(&Command::TexImage(TexImage { level: 1, width: 1, height: 1, buffer: tex::NO_BUFFER, ..image }))
                .unwrap();
        });
        let mut exec = recording();
        create(&mut exec, 7);
        assert_eq!(
            run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]),
            completion(CompletionKind::Retired, 7, 1, 0),
            "{target:#x}"
        );
        let empty = TexImage { level: 1, width: 1, height: 1, buffer: tex::NO_BUFFER, ..image };
        assert_eq!(
            exec.backend().calls[2..],
            [
                Call::TexImage3d { context: 7, image, src: Some(vec![ext(0x3000, 48)]) },
                Call::TexSubImage3d { context: 7, image: sub, src: vec![ext(0x3008, 16)] },
                Call::TexImage3d { context: 7, image: empty, src: None },
            ],
            "{target:#x}"
        );
    }
}

#[test]
fn volume_images_follow_their_limits() {
    // ES 3.0.6 §3.8.3: a 3D image is at most MAX_3D_TEXTURE_SIZE in each
    // size at level 0, halving with each level; a 2D array image has at
    // most MAX_ARRAY_TEXTURE_LAYERS layers at every level.
    let none = tex::NO_BUFFER;
    let runs = |target: u32, command: Command, version: Option<u16>| {
        let mut s = stream(7, |e| {
            e.texture_create(5, target).unwrap();
            e.command(&command).unwrap();
        });
        if let Some(version) = version {
            s[4..6].copy_from_slice(&version.to_le_bytes());
        }
        let mut exec = recording();
        create(&mut exec, 7);
        run(&mut exec, 7, 1, &s).status
    };
    let image = |target, w, h, d| Command::TexImage(volume_image(target, w, h, d, none));
    let at = |level, t: Command| match t {
        Command::TexImage(t) => Command::TexImage(TexImage { level, ..t }),
        _ => unreachable!(),
    };
    for (target, command, status) in [
        (tex::TEXTURE_3D, image(tex::TEXTURE_3D, 256, 256, 256), 0),
        (tex::TEXTURE_3D, image(tex::TEXTURE_3D, 1, 1, 0), 0),
        (tex::TEXTURE_3D, image(tex::TEXTURE_3D, 1, 1, 257), EINVAL),
        (tex::TEXTURE_3D, image(tex::TEXTURE_3D, 257, 1, 1), EINVAL),
        (tex::TEXTURE_3D, at(8, image(tex::TEXTURE_3D, 1, 1, 1)), 0),
        (tex::TEXTURE_3D, at(1, image(tex::TEXTURE_3D, 1, 1, 129)), EINVAL),
        (tex::TEXTURE_3D, at(9, image(tex::TEXTURE_3D, 1, 1, 1)), EINVAL),
        (tex::TEXTURE_3D, image(tex::TEXTURE_3D, 1, 1, -1), EINVAL),
        (tex::TEXTURE_2D_ARRAY, image(tex::TEXTURE_2D_ARRAY, 2, 2, 256), 0),
        (tex::TEXTURE_2D_ARRAY, at(5, image(tex::TEXTURE_2D_ARRAY, 1, 1, 256)), 0),
        (tex::TEXTURE_2D_ARRAY, image(tex::TEXTURE_2D_ARRAY, 2, 2, 257), EINVAL),
        // An image names its texture's own target, and a non-square one
        // is no cube face.
        (tex::TEXTURE_2D, image(tex::TEXTURE_3D, 1, 1, 1), EINVAL),
        (tex::TEXTURE_3D, image(tex::TEXTURE_2D_ARRAY, 1, 1, 1), EINVAL),
        (tex::TEXTURE_2D_ARRAY, image(tex::TEXTURE_2D_ARRAY, 4, 1, 1), 0),
    ] {
        assert_eq!(runs(target, command, None), status, "{target:#x} {command:?}");
    }
    // A sub-image's region starts at or past 0 in each size and lies
    // within the limits.
    let sub = TexSubImage {
        texture: 5, target: tex::TEXTURE_3D, level: 0, x: 0, y: 0, z: 0, width: 1, height: 1, depth: 1,
        format: tex::RGBA, type_: tex::UNSIGNED_BYTE, buffer: 0, buffer_offset: 0,
    };
    let src = [ext(0x3000, 64)];
    for (t, status) in [
        (sub, 0),
        (TexSubImage { z: 255, ..sub }, 0),
        (TexSubImage { z: -1, ..sub }, EINVAL),
        (TexSubImage { z: 256, ..sub }, EINVAL),
        (TexSubImage { depth: -1, ..sub }, EINVAL),
        // Its source holds the region's tight bytes.
        (TexSubImage { depth: 17, ..sub }, EINVAL),
    ] {
        let s = stream(7, |e| {
            e.texture_create(5, tex::TEXTURE_3D).unwrap();
            e.command(&Command::TexSubImage(t)).unwrap();
        });
        let mut exec = recording();
        create(&mut exec, 7);
        let want = if status == 0 { CompletionKind::Retired } else { CompletionKind::ContextLost };
        assert_eq!(run_with(&mut exec, 1, &s, &[(KGPU_ACCESS_READ, &src)]), completion(want, 7, 1, status), "{t:?}");
    }
    // A version 23 stream, which only a driver without these targets
    // writes, creates and binds none of them and sets no WRAP_R.
    let v23 = Some(kgpu_stream::KGPU_STREAM_MIN_VERSION);
    let wrap_r = Command::TextureParam { texture: 5, pname: tex::TEXTURE_WRAP_R, value: tex::REPEAT };
    let bind = |target| Command::TextureBind { unit: 0, target, texture: 0 };
    assert_eq!(runs(tex::TEXTURE_2D, wrap_r, v23), EINVAL);
    assert_eq!(runs(tex::TEXTURE_2D, wrap_r, None), 0);
    assert_eq!(runs(tex::TEXTURE_2D, bind(tex::TEXTURE_3D), v23), EINVAL);
    assert_eq!(runs(tex::TEXTURE_2D, bind(tex::TEXTURE_2D_ARRAY), v23), EINVAL);
    assert_eq!(runs(tex::TEXTURE_2D, bind(tex::TEXTURE_3D), None), 0);
    let mut s = stream(7, |e| e.texture_create(5, tex::TEXTURE_3D).unwrap());
    s[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
    assert_faults_before_running(&s, EINVAL);
}

#[test]
fn layer_copies_reach_the_backend() {
    // glCopyTexSubImage3D: a copy in which no component changes size is
    // one platform copy into the layer; a flipped or converting one is
    // read as RGBA8 and uploaded into that layer through executor memory.
    let setup = [
        Command::SurfaceCreate { surface: 1, width: 4, height: 4, depth_bits: 0, stencil_bits: 0, format: 0 },
        Command::SurfaceBind { surface: 1 },
    ];
    let copy = TexCopySub {
        texture: 5, target: tex::TEXTURE_2D_ARRAY, level: 0, xoffset: 1, yoffset: 0, zoffset: 2, x: 0, y: 1,
        width: 2, height: 2, format: tex::RGBA, type_: tex::UNSIGNED_BYTE, source_format: tex::RGBA,
        source_type: tex::UNSIGNED_BYTE, flip_y: false,
    };
    let image = TexImage {
        format: tex::RGBA,
        internalformat: tex::RGBA,
        ..volume_image(tex::TEXTURE_2D_ARRAY, 4, 4, 3, tex::NO_BUFFER)
    };
    let s = stream(7, |e| {
        setup.iter().for_each(|c| e.command(c).unwrap());
        e.texture_create(5, tex::TEXTURE_2D_ARRAY).unwrap();
        e.command(&Command::TexImage(image)).unwrap();
        e.command(&Command::TexCopySub(copy)).unwrap();
        e.command(&Command::TexCopySub(TexCopySub { flip_y: true, ..copy })).unwrap();
        e.command(&Command::TexCopySub(TexCopySub { source_type: tex::UNSIGNED_SHORT_4_4_4_4, ..copy })).unwrap();
    });
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let calls = exec.backend().calls.clone();
    let at = calls.iter().position(|c| matches!(c, Call::TexImage3d { .. })).unwrap();
    let layer = |y, src: Vec<u8>| Call::TexSubImage3dBytes {
        context: 7,
        image: TexSubImage {
            texture: 5, target: tex::TEXTURE_2D_ARRAY, level: 0, x: 1, y, z: 2, width: 2, height: 2, depth: 1,
            format: tex::RGBA, type_: tex::UNSIGNED_BYTE, buffer: 0, buffer_offset: 0,
        },
        src,
    };
    let read = Call::ReadRgba8 { context: 7, x: 0, y: 1, w: 2, h: 2 };
    let rows = match &calls[at + 3] {
        Call::TexSubImage3dBytes { src, .. } => src.clone(),
        other => panic!("{other:?}"),
    };
    let straight = match &calls[at + 5] {
        Call::TexSubImage3dBytes { src, .. } => src.clone(),
        other => panic!("{other:?}"),
    };
    // The flipped copy holds the same two rows, reversed.
    assert_eq!(straight.len(), 16);
    assert_eq!(rows, [&straight[8..], &straight[..8]].concat());
    assert_eq!(
        calls[at + 1..],
        [
            Call::TexCopySub3d { context: 7, copy },
            read.clone(),
            layer(0, rows),
            read,
            layer(0, straight.clone()),
        ]
    );
    // Only a 3D or 2D array image takes a layer copy, into a region of
    // one layer of it, with a pair WebGL 2 copies.
    for (t, target) in [
        (TexCopySub { target: tex::TEXTURE_2D, ..copy }, tex::TEXTURE_2D),
        (TexCopySub { zoffset: -1, ..copy }, tex::TEXTURE_2D_ARRAY),
        (TexCopySub { zoffset: 256, ..copy }, tex::TEXTURE_2D_ARRAY),
        (TexCopySub { format: tex::RGBA_INTEGER, type_: tex::INT, ..copy }, tex::TEXTURE_2D_ARRAY),
    ] {
        let s = stream(7, |e| {
            setup.iter().for_each(|c| e.command(c).unwrap());
            e.texture_create(5, target).unwrap();
            e.command(&Command::TexCopySub(t)).unwrap();
        });
        assert_faults_before_running(&s, EINVAL);
    }
}

#[test]
fn unpack_buffer_uploads_read_the_other_twin() {
    // An upload from a pixel unpack buffer: WebGL 2 binds only other data
    // there, so the upload makes that twin, and hands the backend the
    // record's layout.
    let setup = [
        Command::BufferCreate { buffer: 4 },
        Command::BufferData {
            buffer: 4, size: 64, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ELEMENT_ARRAY_BUFFER,
            src_offset: 0,
        },
    ];
    let upload = kgpu_stream::TexSubImageFromBuffer {
        texture: 5, target: tex::TEXTURE_3D, level: 0, x: 0, y: 0, z: 0, width: 2, height: 2, depth: 2,
        format: tex::RGBA, type_: tex::UNSIGNED_BYTE, buffer: 4, offset: 0, row_length: 0, image_height: 0,
        alignment: 4,
    };
    let s = stream(7, |e| {
        setup.iter().for_each(|c| e.command(c).unwrap());
        e.texture_create(5, tex::TEXTURE_3D).unwrap();
        e.command(&Command::TexSubImageFromBuffer(upload)).unwrap();
    });
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let calls = exec.backend().calls.clone();
    let at = calls.iter().position(|c| matches!(c, Call::CreateBuffer { twin: Twin::Other, .. })).unwrap();
    assert_eq!(
        calls[at..],
        [
            Call::CreateBuffer { context: 7, buffer: 4, twin: Twin::Other },
            Call::SeedBuffer { context: 7, buffer: 4, from: Twin::Element, size: 64, usage: buf::STREAM_DRAW },
            Call::TexSubImageFromBuffer { context: 7, upload },
        ]
    );
    // The bytes lie inside the store, at an offset of a multiple of the
    // type's size, in a region of the texture's target.
    let float = kgpu_stream::TexSubImageFromBuffer { type_: tex::FLOAT, width: 1, height: 1, depth: 1, ..upload };
    let f32_image = TexImage {
        internalformat: tex::RGBA32F,
        type_: tex::FLOAT,
        ..volume_image(tex::TEXTURE_3D, 1, 1, 1, tex::NO_BUFFER)
    };
    for (t, status) in [
        (upload, 0),
        (kgpu_stream::TexSubImageFromBuffer { offset: 1, ..upload }, 0),
        (kgpu_stream::TexSubImageFromBuffer { offset: 33, ..upload }, EINVAL),
        (kgpu_stream::TexSubImageFromBuffer { row_length: 8, ..upload }, EINVAL),
        (kgpu_stream::TexSubImageFromBuffer { z: -1, ..upload }, EINVAL),
        (kgpu_stream::TexSubImageFromBuffer { target: tex::TEXTURE_2D, ..upload }, EINVAL),
        (kgpu_stream::TexSubImageFromBuffer { buffer: 9, ..upload }, ENOENT),
        (float, 0),
        (kgpu_stream::TexSubImageFromBuffer { offset: 2, ..float }, EINVAL),
    ] {
        let s = stream(7, |e| {
            setup.iter().for_each(|c| e.command(c).unwrap());
            e.texture_create(5, tex::TEXTURE_3D).unwrap();
            e.command(&Command::TexImage(f32_image)).unwrap();
            e.command(&Command::TexSubImageFromBuffer(t)).unwrap();
        });
        let mut exec = recording();
        create(&mut exec, 7);
        let want = if status == 0 { CompletionKind::Retired } else { CompletionKind::ContextLost };
        assert_eq!(run(&mut exec, 7, 1, &s), completion(want, 7, 1, status), "{t:?}");
    }
}

/// The committed replays (tests/graphics/replays/, slice 7 Task 11): each
/// decodes, and plans and runs against the recording backend to its named
/// present with no fault and every recorded answer and frame matched. The
/// files are zstd-compressed; the dev shell's `zstd` decompresses them, as
/// a Rust zstd crate would add a Cargo.lock entry that re-keys the kernel
/// and every kandelo-gl program.
mod committed {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    fn dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/graphics/replays")
    }

    fn manifest() -> std::string::String {
        std::fs::read_to_string(dir().join("manifest.json")).expect("tests/graphics/replays/manifest.json")
    }

    fn plan(name: &str) {
        let file = dir().join(format!("{name}.kgr.zst"));
        let out = Command::new("zstd").args(["-dc", "--long=27"]).arg(&file).output()
            .unwrap_or_else(|e| panic!("run zstd (the dev shell provides it): {e}"));
        assert!(out.status.success(), "zstd -d {}: {}", file.display(), std::string::String::from_utf8_lossy(&out.stderr));
        let bytes = out.stdout;
        let header = ReplayHeader::decode(&bytes).unwrap();
        header.check_versions().unwrap_or_else(|e| panic!("{name}: {e}"));
        let manifest = manifest();
        assert!(manifest.contains(&format!("\"present\": {}", header.present)), "{name}: the manifest names another present");
        let mut exec = recording();
        let mut replayer = Replayer::new();
        let mut frames = 0;
        for piece in bytes.chunks(1 << 20) {
            let mut step = replayer.feed(&mut exec, piece).unwrap_or_else(|f| panic!("{name}: {f}"));
            loop {
                // The recording backend keeps every call; a long replay
                // needs none of them.
                exec.backend_mut().calls.clear();
                match step {
                    crate::replay::Step::Frame(_) => {
                        frames += 1;
                        step = replayer.feed(&mut exec, &[]).unwrap_or_else(|f| panic!("{name}: {f}"));
                    }
                    _ => break,
                }
            }
        }
        assert_eq!(replayer.finish(), Ok(u64::from(header.present)), "{name}");
        assert!(frames >= 1, "{name}: no frame drawn");
    }

    macro_rules! replays {
        ($($test:ident => $name:literal),* $(,)?) => {
            $(#[test] fn $test() { plan($name); })*
            const NAMES: &[&str] = &[$($name),*];
        };
    }

    replays! {
        replay_cage_foot_plans_without_fault => "cage-foot",
        replay_ffplay_test_pattern_plans_without_fault => "ffplay-test-pattern",
        replay_freeciv_early_map_plans_without_fault => "freeciv-early-map",
        replay_freeciv_main_menu_plans_without_fault => "freeciv-main-menu",
        replay_love_pong_plans_without_fault => "love-pong",
        replay_modeset_frame_plans_without_fault => "modeset-frame",
        replay_scummvm_launcher_plans_without_fault => "scummvm-launcher",
        replay_sdl2_default_shader_plans_without_fault => "sdl2-default-shader",
        replay_sway_two_foots_plans_without_fault => "sway-two-foots",
    }

    #[test]
    fn replay_manifest_names_exactly_the_tested_replays() {
        let manifest = manifest();
        let named: Vec<&str> = manifest.match_indices("\"name\": \"").map(|(at, m)| {
            let rest = &manifest[at + m.len()..];
            &rest[..rest.find('"').unwrap()]
        }).collect();
        let mut tested = NAMES.to_vec();
        tested.sort_unstable();
        let mut named = named;
        named.sort_unstable();
        assert_eq!(named, tested, "every committed replay needs its replay_<name>_plans_without_fault test");
    }
}

#[test]
fn es3_texture_params_reach_the_backend() {
    // OpenGL ES 3.0's level range, level of detail range and depth
    // comparison (ES 3.0.6 §3.8.7): the integer and enum ones reach the
    // backend's integer call, a level of detail its float call with the
    // value word's float. Each is version 24's, with Table 3.16's values.
    let params = [
        (tex::TEXTURE_BASE_LEVEL, 2),
        (tex::TEXTURE_MAX_LEVEL, 5),
        (tex::TEXTURE_COMPARE_MODE, tex::COMPARE_REF_TO_TEXTURE),
        (tex::TEXTURE_COMPARE_FUNC, draw::ALWAYS),
        (tex::TEXTURE_MIN_LOD, (-2.5f32).to_bits()),
        (tex::TEXTURE_MAX_LOD, 3.25f32.to_bits()),
    ];
    let s = stream(7, |e| {
        e.texture_create(5, tex::TEXTURE_2D).unwrap();
        for (pname, value) in params {
            e.command(&Command::TextureParam { texture: 5, pname, value }).unwrap();
        }
    });
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let got: Vec<_> = exec
        .backend()
        .calls
        .iter()
        .filter(|c| matches!(c, Call::TextureParam { .. } | Call::TextureParamF { .. }))
        .cloned()
        .collect();
    let int = |pname, value| Call::TextureParam { context: 7, texture: 5, pname, value };
    let float = |pname, value| Call::TextureParamF { context: 7, texture: 5, pname, value };
    assert_eq!(
        got,
        [
            int(tex::TEXTURE_BASE_LEVEL, 2),
            int(tex::TEXTURE_MAX_LEVEL, 5),
            int(tex::TEXTURE_COMPARE_MODE, tex::COMPARE_REF_TO_TEXTURE),
            int(tex::TEXTURE_COMPARE_FUNC, draw::ALWAYS),
            float(tex::TEXTURE_MIN_LOD, -2.5),
            float(tex::TEXTURE_MAX_LOD, 3.25),
        ]
    );
    let runs = |pname, value, version: u16| {
        let mut s = stream(7, |e| {
            e.texture_create(5, tex::TEXTURE_2D).unwrap();
            e.command(&Command::TextureParam { texture: 5, pname, value }).unwrap();
        });
        s[4..6].copy_from_slice(&version.to_le_bytes());
        let mut exec = recording();
        create(&mut exec, 7);
        run(&mut exec, 7, 1, &s).status
    };
    let v23 = kgpu_stream::KGPU_STREAM_MIN_VERSION;
    let v24 = 24;
    assert_eq!(runs(tex::TEXTURE_BASE_LEVEL, 1, v23), EINVAL);
    assert_eq!(runs(tex::TEXTURE_MAX_LOD, 0, v23), EINVAL);
    assert_eq!(runs(tex::TEXTURE_BASE_LEVEL, -1i32 as u32, v24), EINVAL);
    assert_eq!(runs(tex::TEXTURE_COMPARE_MODE, tex::LINEAR, v24), EINVAL);
    assert_eq!(runs(tex::TEXTURE_COMPARE_FUNC, draw::ALWAYS + 1, v24), EINVAL);
    assert_eq!(runs(tex::TEXTURE_MAX_LEVEL, 0, v24), 0);
}

#[test]
fn tex_storage_reaches_the_backend_for_its_own_target() {
    // ES 3.0.6 §3.8.4: every level at once, checked against the record's
    // rules and the texture's own target before the backend sees it.
    let storage = kgpu_stream::TexStorage {
        texture: 5,
        target: tex::TEXTURE_3D,
        levels: 3,
        internalformat: tex::RGBA8,
        width: 4,
        height: 2,
        depth: 8,
    };
    let runs = |created: u32, t: kgpu_stream::TexStorage| {
        let s = stream(7, |e| {
            e.texture_create(5, created).unwrap();
            e.command(&Command::TexStorage(t)).unwrap();
        });
        let mut exec = recording();
        create(&mut exec, 7);
        let status = run(&mut exec, 7, 1, &s).status;
        let calls: Vec<_> =
            exec.backend().calls.iter().filter(|c| matches!(c, Call::TexStorage { .. })).cloned().collect();
        (status, calls)
    };
    assert_eq!(runs(tex::TEXTURE_3D, storage), (0, vec![Call::TexStorage { context: 7, storage }]));
    let cube = kgpu_stream::TexStorage { target: tex::TEXTURE_CUBE_MAP, width: 8, height: 8, depth: 1, ..storage };
    assert_eq!(runs(tex::TEXTURE_CUBE_MAP, cube).0, 0);
    let depth = kgpu_stream::TexStorage { internalformat: tex::DEPTH24_STENCIL8, ..storage };
    assert_eq!(runs(tex::TEXTURE_2D_ARRAY, kgpu_stream::TexStorage { target: tex::TEXTURE_2D_ARRAY, ..depth }).0, 0);
    for (created, t) in [
        (tex::TEXTURE_2D_ARRAY, storage),
        (tex::TEXTURE_3D, kgpu_stream::TexStorage { levels: 5, ..storage }),
        (tex::TEXTURE_3D, kgpu_stream::TexStorage { internalformat: tex::RGBA, ..storage }),
        (tex::TEXTURE_3D, depth),
        (tex::TEXTURE_CUBE_MAP, kgpu_stream::TexStorage { width: 4, ..cube }),
    ] {
        assert_eq!(runs(created, t), (EINVAL, vec![]), "{t:?}");
    }
}

#[test]
fn sampler_objects_reach_the_backend_and_keep_their_table() {
    // ES 3.0.6 §3.8.2: a sampler is created, parameterized (a level of
    // detail by the float call), bound to units and destroyed, in stream
    // order; the backend sees each call as the record named it.
    let s = stream(7, |e| {
        e.command(&Command::SamplerCreate { sampler: 3 }).unwrap();
        e.command(&Command::SamplerParam { sampler: 3, pname: tex::TEXTURE_MIN_FILTER, value: tex::NEAREST })
            .unwrap();
        e.command(&Command::SamplerParam { sampler: 3, pname: tex::TEXTURE_MAX_LOD, value: 1.5f32.to_bits() })
            .unwrap();
        e.command(&Command::SamplerParam {
            sampler: 3,
            pname: tex::TEXTURE_COMPARE_MODE,
            value: tex::COMPARE_REF_TO_TEXTURE,
        })
        .unwrap();
        e.command(&Command::SamplerBind { unit: draw::UNITS - 1, sampler: 3 }).unwrap();
        e.command(&Command::SamplerBind { unit: 0, sampler: 0 }).unwrap();
        e.command(&Command::SamplerDestroy { sampler: 3 }).unwrap();
        // The name is free again once destroyed.
        e.command(&Command::SamplerCreate { sampler: 3 }).unwrap();
    });
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run(&mut exec, 7, 1, &s), completion(CompletionKind::Retired, 7, 1, 0));
    let got: Vec<_> = exec
        .backend()
        .calls
        .iter()
        .filter(|c| {
            matches!(
                c,
                Call::CreateSampler { .. }
                    | Call::DestroySampler { .. }
                    | Call::SamplerParam { .. }
                    | Call::SamplerParamF { .. }
                    | Call::SamplerBind { .. }
            )
        })
        .cloned()
        .collect();
    assert_eq!(
        got,
        [
            Call::CreateSampler { context: 7, sampler: 3 },
            Call::SamplerParam { context: 7, sampler: 3, pname: tex::TEXTURE_MIN_FILTER, value: tex::NEAREST },
            Call::SamplerParamF { context: 7, sampler: 3, pname: tex::TEXTURE_MAX_LOD, value: 1.5 },
            Call::SamplerParam {
                context: 7,
                sampler: 3,
                pname: tex::TEXTURE_COMPARE_MODE,
                value: tex::COMPARE_REF_TO_TEXTURE
            },
            Call::SamplerBind { context: 7, unit: draw::UNITS - 1, sampler: 3 },
            Call::SamplerBind { context: 7, unit: 0, sampler: 0 },
            Call::DestroySampler { context: 7, sampler: 3 },
            Call::CreateSampler { context: 7, sampler: 3 },
        ]
    );
    // The table outlives the stream: a later stream names the sampler.
    let later = stream(7, |e| {
        e.command(&Command::SamplerBind { unit: 1, sampler: 3 }).unwrap();
    });
    assert_eq!(run(&mut exec, 7, 2, &later).status, 0);
}

#[test]
fn sampler_records_are_refused_outside_their_rules() {
    let runs = |commands: &[Command]| {
        let s = stream(7, |e| {
            e.command(&Command::SamplerCreate { sampler: 3 }).unwrap();
            for c in commands {
                e.command(c).unwrap();
            }
        });
        let mut exec = recording();
        create(&mut exec, 7);
        run(&mut exec, 7, 1, &s).status
    };
    let param = |pname, value| Command::SamplerParam { sampler: 3, pname, value };
    // Names: 0, a live one again, and ones never created.
    assert_eq!(runs(&[Command::SamplerCreate { sampler: 0 }]), EINVAL);
    assert_eq!(runs(&[Command::SamplerCreate { sampler: 3 }]), EEXIST);
    assert_eq!(runs(&[Command::SamplerDestroy { sampler: 4 }]), ENOENT);
    assert_eq!(runs(&[Command::SamplerBind { unit: 0, sampler: 4 }]), ENOENT);
    assert_eq!(runs(&[param(tex::TEXTURE_MIN_FILTER, tex::NEAREST), Command::SamplerDestroy { sampler: 3 }]), 0);
    assert_eq!(runs(&[Command::SamplerDestroy { sampler: 3 }, param(tex::TEXTURE_WRAP_S, tex::REPEAT)]), ENOENT);
    // A unit past the executor's.
    assert_eq!(runs(&[Command::SamplerBind { unit: draw::UNITS, sampler: 3 }]), EINVAL);
    // Only a sampler object's parameters, each with a legal value: no
    // level range, which only a texture object has.
    assert_eq!(runs(&[param(tex::TEXTURE_BASE_LEVEL, 0)]), EINVAL);
    assert_eq!(runs(&[param(tex::TEXTURE_MAX_LEVEL, 4)]), EINVAL);
    assert_eq!(runs(&[param(tex::TEXTURE_WRAP_R, tex::LINEAR)]), EINVAL);
    assert_eq!(runs(&[param(tex::TEXTURE_MAG_FILTER, tex::NEAREST_MIPMAP_NEAREST)]), EINVAL);
    assert_eq!(runs(&[param(tex::TEXTURE_COMPARE_FUNC, draw::ALWAYS + 1)]), EINVAL);
    assert_eq!(runs(&[param(tex::TEXTURE_WRAP_R, tex::MIRRORED_REPEAT)]), 0);
    assert_eq!(runs(&[param(tex::TEXTURE_MIN_LOD, f32::NAN.to_bits())]), 0);
    // The table's limit.
    let mut s = vec![0u8; 16 * (MAX_SAMPLERS_PER_CONTEXT + 2)];
    let mut e = Encoder::new(&mut s, 7);
    for sampler in 1..=MAX_SAMPLERS_PER_CONTEXT as u32 + 1 {
        e.command(&Command::SamplerCreate { sampler }).unwrap();
    }
    let n = e.finish().unwrap();
    s.truncate(n);
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run(&mut exec, 7, 1, &s).status, ENOSPC);
    // Version 23 streams have no sampler records at all.
    let mut v23 = stream(7, |e| {
        e.command(&Command::SamplerCreate { sampler: 3 }).unwrap();
    });
    v23[4..6].copy_from_slice(&kgpu_stream::KGPU_STREAM_MIN_VERSION.to_le_bytes());
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(run(&mut exec, 7, 1, &v23).status, EPROTO);
}

/// An occlusion query of `target` on context 7, as `QueryBegin` and
/// `QueryEnd` name it; the end's result goes to entry 0 (`run`'s and
/// `deferred`'s 64-byte WRITE entry).
fn query_records(target: u32) -> (Command, Command) {
    (Command::QueryBegin { target }, Command::QueryEnd { target, dst: 0 })
}

/// The query calls among `calls`, the result posts included.
fn query_calls(calls: &[Call]) -> Vec<Call> {
    calls
        .iter()
        .filter(|c| {
            matches!(
                c,
                Call::QueryBegin { .. }
                    | Call::QueryEnd { .. }
                    | Call::QueryResult { .. }
                    | Call::QueryDelete { .. }
                    | Call::PostReadback { .. }
            )
        })
        .cloned()
        .collect()
}

#[test]
fn occlusion_query_segments_cover_its_draws_and_post_before_retirement() {
    use crate::backend::{QUERY_NONE, QUERY_PASSED, QUERY_PENDING};
    use kgpu_stream::{draw, query};
    // A query's segment begins at the draw after its begin, and any
    // command a backend may draw for (here a texture creation) ends it,
    // so the next draw begins another. The result is the OR of the
    // segments, posted once the GPU has answered them, before the batch's
    // `Retired`.
    let mut exec = draw_ready();
    let before = exec.backend().calls.len();
    let tri = Command::Draw { mode: draw::TRIANGLES, first: 0, count: 3 };
    let (begin, end) = query_records(query::ANY_SAMPLES_PASSED);
    let commands = [begin, tri, Command::TextureCreate { texture: 9, target: tex::TEXTURE_2D }, tri, end];
    exec.backend_mut().hold_fences(true);
    exec.backend_mut().query_default = QUERY_PENDING;
    deferred(&mut exec, 7, 2, &encode(&commands));
    exec.flush();
    let calls = calls_after(&exec, before).to_vec();
    let asp = query::ANY_SAMPLES_PASSED;
    let first = calls.iter().position(|c| matches!(c, Call::QueryBegin { .. })).unwrap();
    assert!(matches!(calls[first + 1], Call::Draw { .. }));
    assert_eq!(calls[first + 2], Call::QueryEnd { context: 7, target: asp });
    assert!(matches!(calls[first + 3], Call::CreateTexture { .. }));
    assert_eq!(
        query_calls(&calls),
        [
            Call::QueryBegin { context: 7, segment: 1, target: asp },
            Call::QueryEnd { context: 7, target: asp },
            Call::QueryBegin { context: 7, segment: 2, target: asp },
            Call::QueryEnd { context: 7, target: asp },
        ]
    );
    // The fence holds the batch, and then the unanswered segment does.
    assert_eq!(exec.poll(usize::MAX), []);
    exec.backend_mut().hold_fences(false);
    assert_eq!(exec.poll(usize::MAX), []);
    assert_eq!(exec.pending(), 1);
    exec.backend_mut().query_answers = vec![(1, QUERY_NONE), (2, QUERY_PASSED)];
    let mark = exec.backend().calls.len();
    assert_eq!(exec.poll(usize::MAX), [retired(7, 2)]);
    assert_eq!(
        query_calls(calls_after(&exec, mark)),
        [
            Call::QueryResult { context: 7, segment: 1 },
            Call::QueryDelete { context: 7, segment: 1 },
            Call::QueryResult { context: 7, segment: 2 },
            Call::QueryDelete { context: 7, segment: 2 },
            Call::PostReadback { context: 7, dst: target(2, 0, 4), bytes: vec![1, 0, 0, 0] },
        ]
    );

    // A segment that passed answers the query: the rest are deleted
    // unasked, and a query no sample passed answers 0.
    let mut exec = draw_ready();
    let (begin, end) = query_records(query::ANY_SAMPLES_PASSED_CONSERVATIVE);
    let tex = |texture| Command::TextureCreate { texture, target: tex::TEXTURE_2D };
    let commands = [begin, tri, tex(9), tri, end];
    exec.backend_mut().query_answers = vec![(1, QUERY_PASSED)];
    let mark = exec.backend().calls.len();
    assert_eq!(run(&mut exec, 7, 2, &encode(&commands)), retired(7, 2));
    let calls = query_calls(calls_after(&exec, mark));
    assert_eq!(
        calls[4..],
        [
            Call::QueryResult { context: 7, segment: 1 },
            Call::QueryDelete { context: 7, segment: 1 },
            Call::QueryDelete { context: 7, segment: 2 },
            Call::PostReadback { context: 7, dst: target(2, 0, 4), bytes: vec![1, 0, 0, 0] },
        ]
    );
    // No draw, no segment: the result is 0 at once.
    let mark = exec.backend().calls.len();
    let (begin, end) = query_records(query::ANY_SAMPLES_PASSED);
    assert_eq!(run(&mut exec, 7, 3, &encode(&[begin, tex(10), end])), retired(7, 3));
    assert_eq!(
        query_calls(calls_after(&exec, mark)),
        [Call::PostReadback { context: 7, dst: target(3, 0, 4), bytes: vec![0, 0, 0, 0] }]
    );
}

#[test]
fn occlusion_query_segments_end_when_another_context_runs() {
    use crate::backend::QUERY_PASSED;
    use kgpu_stream::{draw, query};
    // Every kgpu context shares one platform context: a query's segment
    // ends before another context's work, whose draws it must not count,
    // and its next draw begins another segment. Both targets segment
    // alike.
    let mut exec = draw_ready();
    create(&mut exec, 8);
    let tri = Command::Draw { mode: draw::TRIANGLES, first: 0, count: 3 };
    let asp = query::ANY_SAMPLES_PASSED;
    let conservative = query::ANY_SAMPLES_PASSED_CONSERVATIVE;
    let before = exec.backend().calls.len();
    deferred(&mut exec, 7, 2, &encode(&[Command::QueryBegin { target: asp }, Command::QueryBegin { target: conservative }, tri]));
    deferred(&mut exec, 8, 1, &setup_clear(8));
    deferred(
        &mut exec,
        7,
        3,
        &encode(&[tri, Command::QueryEnd { target: asp, dst: 0 }, Command::QueryEnd { target: conservative, dst: query::NO_RESULT }]),
    );
    exec.backend_mut().query_answers = vec![(3, QUERY_PASSED)];
    exec.flush();
    assert_eq!(exec.poll(usize::MAX), [retired(7, 3), retired(8, 1)]);
    let calls = calls_after(&exec, before).to_vec();
    let other = calls.iter().position(|c| matches!(c, Call::CreateSurface { context: 8, .. })).unwrap();
    // Context 7's segments ended before context 8's first call.
    assert_eq!(
        query_calls(&calls[..other]),
        [
            Call::QueryBegin { context: 7, segment: 1, target: asp },
            Call::QueryBegin { context: 7, segment: 2, target: conservative },
            Call::QueryEnd { context: 7, target: asp },
            Call::QueryEnd { context: 7, target: conservative },
        ]
    );
    assert_eq!(
        query_calls(&calls[other..]),
        [
            Call::QueryBegin { context: 7, segment: 3, target: asp },
            Call::QueryBegin { context: 7, segment: 4, target: conservative },
            Call::QueryEnd { context: 7, target: asp },
            // The conservative query is deleted with no result.
            Call::QueryEnd { context: 7, target: conservative },
            Call::QueryDelete { context: 7, segment: 2 },
            Call::QueryDelete { context: 7, segment: 4 },
            // Segment 1 answered none, segment 3 passed.
            Call::QueryResult { context: 7, segment: 1 },
            Call::QueryDelete { context: 7, segment: 1 },
            Call::QueryResult { context: 7, segment: 3 },
            Call::QueryDelete { context: 7, segment: 3 },
            Call::PostReadback { context: 7, dst: target(3, 0, 4), bytes: vec![1, 0, 0, 0] },
        ]
    );
}

#[test]
fn a_query_active_across_batches_keeps_only_unanswered_segments() {
    use kgpu_stream::{draw, query};
    // A query left active across runs folds each answered segment in at
    // the poll, so its segments do not pile up.
    let mut exec = draw_ready();
    let tri = Command::Draw { mode: draw::TRIANGLES, first: 0, count: 3 };
    let asp = query::ANY_SAMPLES_PASSED;
    let mark = exec.backend().calls.len();
    assert_eq!(run(&mut exec, 7, 2, &encode(&[Command::QueryBegin { target: asp }, tri])), retired(7, 2));
    assert_eq!(run(&mut exec, 7, 3, &encode(&[tri])), retired(7, 3));
    assert_eq!(
        query_calls(calls_after(&exec, mark)),
        [
            Call::QueryBegin { context: 7, segment: 1, target: asp },
            Call::QueryEnd { context: 7, target: asp },
            Call::QueryResult { context: 7, segment: 1 },
            Call::QueryDelete { context: 7, segment: 1 },
            Call::QueryBegin { context: 7, segment: 2, target: asp },
            Call::QueryEnd { context: 7, target: asp },
            Call::QueryResult { context: 7, segment: 2 },
            Call::QueryDelete { context: 7, segment: 2 },
        ]
    );
    let mark = exec.backend().calls.len();
    assert_eq!(run(&mut exec, 7, 4, &encode(&[Command::QueryEnd { target: asp, dst: 0 }])), retired(7, 4));
    assert_eq!(
        query_calls(calls_after(&exec, mark)),
        [Call::PostReadback { context: 7, dst: target(4, 0, 4), bytes: vec![0, 0, 0, 0] }]
    );
}

#[test]
fn a_query_result_keeps_a_batch_that_ends_in_a_read_fenced() {
    use kgpu_stream::{draw, query};
    // A batch whose last command is a read retires at its flush, but a
    // query result in it needs the GPU's answer, so the batch is fenced.
    let mut exec = draw_ready();
    let tri = Command::Draw { mode: draw::TRIANGLES, first: 0, count: 3 };
    let (begin, end) = query_records(query::ANY_SAMPLES_PASSED);
    let read = Command::BufferRead { buffer: 2, offset: 0, size: 4, dst: 0 };
    let fences = exec.backend().fences_inserted;
    deferred(&mut exec, 7, 2, &encode(&[begin, tri, end, read]));
    exec.flush();
    assert_eq!(exec.backend().fences_inserted, fences + 1);
    assert_eq!(exec.poll(usize::MAX), [retired(7, 2)]);
    // Without one, the read's shortcut stands.
    deferred(&mut exec, 7, 3, &encode(&[read]));
    exec.flush();
    assert_eq!(exec.backend().fences_inserted, fences + 1);
}

#[test]
fn a_faulted_or_destroyed_context_ends_and_forgets_its_queries() {
    use crate::backend::QUERY_PENDING;
    use kgpu_stream::{draw, query};
    let tri = Command::Draw { mode: draw::TRIANGLES, first: 0, count: 3 };
    let asp = query::ANY_SAMPLES_PASSED;
    // A fault ends the open segment before the context's objects go, and
    // drops its result still waiting in a fenced batch.
    let mut exec = draw_ready();
    exec.backend_mut().query_default = QUERY_PENDING;
    deferred(&mut exec, 7, 2, &encode(&[Command::QueryBegin { target: asp }, tri, Command::QueryEnd { target: asp, dst: 0 }]));
    exec.flush();
    assert_eq!(exec.poll(usize::MAX), []);
    let mark = exec.backend().calls.len();
    exec.backend_mut().draw_result = Err(EIO);
    let s = encode(&[Command::QueryBegin { target: asp }, tri]);
    assert_eq!(run(&mut exec, 7, 3, &s), completion(CompletionKind::ContextLost, 7, 3, EPROTO));
    let calls = calls_after(&exec, mark).to_vec();
    let destroyed = calls.iter().position(|c| *c == Call::DestroyContext { context: 7 }).unwrap();
    assert_eq!(
        query_calls(&calls[..destroyed]),
        [
            Call::QueryBegin { context: 7, segment: 2, target: asp },
            Call::QueryEnd { context: 7, target: asp },
            Call::QueryDelete { context: 7, segment: 2 },
            Call::QueryDelete { context: 7, segment: 1 },
        ]
    );
    exec.backend_mut().query_default = crate::backend::QUERY_PASSED;
    exec.poll(usize::MAX);
    assert!(!exec.backend().calls.iter().any(|c| matches!(c, Call::PostReadback { .. })));

    // A destroy ends and deletes an active query's segments.
    let mut exec = draw_ready();
    exec.backend_mut().query_default = QUERY_PENDING;
    deferred(&mut exec, 7, 2, &encode(&[Command::QueryBegin { target: asp }, tri]));
    let mark = exec.backend().calls.len();
    assert_eq!(exec.answer(&control(SubmissionKind::ContextDestroy, 7), &[]).kind, CompletionKind::Retired);
    assert_eq!(
        query_calls(calls_after(&exec, mark)),
        [Call::QueryEnd { context: 7, target: asp }, Call::QueryDelete { context: 7, segment: 1 }]
    );
}

#[test]
fn query_records_fault_before_running() {
    use kgpu_stream::query;
    let asp = query::ANY_SAMPLES_PASSED;
    let begin = Command::QueryBegin { target: asp };
    let end = |dst| Command::QueryEnd { target: asp, dst };
    // Another target, a second begin of an active target, an end of one
    // with no active query, and a result entry that is no WRITE entry of
    // the table.
    for commands in [
        vec![Command::QueryBegin { target: 0x8C88 }],
        vec![begin, Command::QueryEnd { target: 0x8C88, dst: 0 }],
        vec![begin, begin],
        vec![end(0)],
        vec![begin, end(0), end(query::NO_RESULT)],
        vec![begin, end(1)],
    ] {
        assert_faults_before_running(&encode(&commands), EINVAL);
    }
    // An entry too small for the result.
    let mut exec = recording();
    create(&mut exec, 7);
    let s = encode(&[begin, end(0)]);
    let small = [ext(0x2000, 3)];
    assert_eq!(
        exec.answer(&submit(7, 1, s.len(), &[(KGPU_ACCESS_WRITE, &small)]), &s),
        completion(CompletionKind::ContextLost, 7, 1, EINVAL)
    );
    let read = [ext(0x2000, 4)];
    let mut exec = recording();
    create(&mut exec, 7);
    assert_eq!(
        exec.answer(&submit(7, 1, s.len(), &[(KGPU_ACCESS_READ, &read)]), &s),
        completion(CompletionKind::ContextLost, 7, 1, EINVAL)
    );
}
