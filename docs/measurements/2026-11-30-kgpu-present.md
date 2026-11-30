# kgpu presentation: frame pacing and relay cost

## What this measures

Since slice 5 Task 8b, a kgpu display machine's frames are drawn in the
GPU worker by the executor's presenter, taken with
`transferToImageBitmap()`, and relayed by the kernel worker (`KgpuHost`)
to the embedder's display port, where `attachKgpuDisplaySink` shows them
(ruling G2). Open decision 3 kept this relay instead of transferring the
page's canvas into the GPU worker, on the condition that frame pacing is
not measurably worse than the kernel worker's own presenter. This note
records, per engine:

- the guest's pacing: the interval between `DRM_EVENT_FLIP_COMPLETE`
  events of a program that flips continuously, on a kgpu display machine
  and, as the baseline, on an ordinary memory-group machine presented by
  the kernel worker (`kmsAttachCanvas`, `webgl2-scanout`, a bitmap relay
  on a grouped machine);
- the sink's pacing: the interval between frames shown;
- the relay's per-frame cost: from the GPU worker's
  `transferToImageBitmap()` to the sink's `transferFromImageBitmap()`,
  both on `performance.timeOrigin + performance.now()`;
- the GPU worker's per-vblank executor call (`ge_vblank`, which applies
  records and composes the frame).

## Method

`apps/browser-demos/test/kgpu-kms.spec.ts`, test
`present_pacing_against_the_kernel_worker_presenter`:

- `programs/kgpu-kms-dumb.c` (a grouped program, 640x480 XRGB8888 dumb
  buffers, a gamma ramp and a 64x64 cursor) does 120 page flips with
  events, each issued when the previous event arrives, first on a display
  machine whose sink is a page canvas, then on an ordinary machine.
- Intervals skip the first ten flips (and sink frames), which pay
  one-time costs (worker start, the present program's compile); the
  first flip's interval is reported separately.
- The CPU plane changes every vblank as far as the presenter knows, so
  every vblank presents a frame whose upload is the whole 1.2 MB plane:
  the worst case for this resolution.

Run 2026-11-30 on Playwright headless Firefox 155.0, WebKit 26.6 and
Chromium 153.0.8010.12 (macOS, Apple GPU), one engine at a time, on a
shared 18-core machine (load average about 8). The executor is
`kandelo_gpu_executor32.wasm` built from this change. Raw results:
`pacing.json` in each engine's Playwright output.

## Results

Milliseconds; 109 flip intervals and 101-102 sink intervals per row.

| Engine | Flips, kgpu: median / p95 / max | Flips, kernel worker: median / p95 / max | First flip: kgpu / kernel worker |
|---|---|---|---|
| Firefox 155.0 | 16.66 / 16.82 / 17.28 | 16.66 / 16.70 / 33.32 | 33.5 / 133.3 |
| WebKit 26.6 | 17.02 / 17.04 / 17.10 | 16.68 / 18.66 / 32.28 | 17.0 / 163.6 |
| Chromium 153 | 17.01 / 17.04 / 17.55 | 16.67 / 16.68 / 16.68 | 16.9 / 116.7 |

| Engine | Sink frames: median / p95 / max interval | Relay: median / p95 / max | `ge_vblank`: median / p95 |
|---|---|---|---|
| Firefox 155.0 | 16.62 / 22.26 / 23.38 | 0.20 / 0.36 / 0.50 | 2.2 / 2.8 |
| WebKit 26.6 | 16.90 / 17.34 / 28.22 | 0.54 / 0.90 / 2.06 | 0.6 / 0.9 |
| Chromium 153 | 16.95 / 17.21 / 17.49 | 0.07 / 0.12 / 0.32 | 0.54 / 0.65 |

## Findings

- **The relay is cheap.** From capture in the GPU worker to the sink's
  `transferFromImageBitmap` takes 0.07 ms (Chromium), 0.20 ms (Firefox)
  and 0.54 ms (WebKit) at the median, under 1 ms at p95 on every engine:
  two `postMessage` hops of a transferred bitmap, with no copy. Nothing
  here argues for transferring the page canvas into the GPU worker.
- **No frame was queued or lost to the relay.** The sink shows a frame
  per vblank at the vblank rate; the acknowledgement keeps at most one in
  flight (`sink_backpressure_skips_frames` on Node checks the skip).
- **Guest pacing is as regular as the kernel worker's, but not at the
  same rate on WebKit and Chromium.** On a display machine the flips are
  very regular (p95 within 0.2 ms of the median, no interval over 20 ms
  on any engine, where the kernel worker's presenter had one 33 ms
  interval on Firefox and WebKit). But their median is 17.0 ms on WebKit
  and Chromium, about 58.8 Hz, where the kernel worker's vblanks run at
  16.67 ms; on Firefox both run at 16.66 ms. The sink's intervals show the
  same 17 ms, so it is the GPU worker's vblank clock that runs slow, not
  the guest's view of it and not the relay. The cause is not yet
  established. Both workers run the same `VblankClock`; one candidate is
  the clock's timer path, which restarts its schedule when a timer fires
  more than half a period late, so timers that are always slightly late
  lose the lateness they accumulated each time the schedule restarts.
  This is a measurable difference against the kernel worker's presenter,
  so by Open decision 3 it is reported for a decision before slice 7; it
  belongs to the GPU worker's clock, which runs there whichever way
  frames reach the page.
- **The first frame no longer stalls.** The present program now starts
  compiling when a display machine's GPU worker starts; before that
  change the first flip on Chromium took 420 ms (a compile in the first
  vblank). The first flip on a display machine now takes 17-34 ms; the
  kernel worker's presenter takes 117-164 ms for its first.
- **Per-vblank cost.** Composing a frame, including the 1.2 MB plane
  upload, takes 0.5-0.7 ms of the GPU worker's time on WebKit and
  Chromium, 2.2 ms on Firefox.
