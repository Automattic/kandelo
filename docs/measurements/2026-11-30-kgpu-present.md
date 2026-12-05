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
`kandelo_gpu_executor32.wasm` built from this change. Raw results are
kept with the task's evidence, not in Playwright's output, which is not
retained: `.context/s5t8b/measurements/pacing-<engine>.json` in the
worktree that ran them.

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
- **The GPU worker's vblanks run at 60 Hz on every engine.** The
  first version of this note read the median flip interval, 17.0 ms on
  WebKit and Chromium, as a 58.8 Hz clock (defect D2). It was not: the
  mean is 16.67 ms there too. See "The vblank rate" below.
- **The first frame no longer stalls.** The present program now starts
  compiling when a display machine's GPU worker starts; before that
  change the first flip on Chromium took 420 ms (a compile in the first
  vblank). The first flip on a display machine now takes 17-34 ms; the
  kernel worker's presenter takes 117-164 ms for its first.
- **Per-vblank cost.** Composing a frame, including the 1.2 MB plane
  upload, takes 0.5-0.7 ms of the GPU worker's time on WebKit and
  Chromium, 2.2 ms on Firefox.

## The vblank rate (defect D2, Rust GPU slice 5 Task 9)

**What was seen.** The GPU worker's flips had a median interval of 17.0
ms on WebKit and Chromium against the kernel worker's 16.67 ms, and the
first version of this note reported that as a clock running at about
58.8 Hz.

**What the clock does.** A trace of the GPU worker's `VblankClock`
(clock starts, whether it followed display frames, and every flip
interval) showed the following, the same on each engine at load 5-12:

- The clock starts once and is never restarted. So it is not the
  candidate the first version named, a schedule restarted after a late
  timer.
- On Chromium and WebKit it runs from its timer:
  - The GPU worker is a nested worker, started by the kernel worker.
    Chromium exposes `requestAnimationFrame` there, but a call throws,
    since a nested worker has no owner document.
    `VblankClock` then falls back to its timer, as it is written to.
  - On WebKit, `vblankFrameScheduler` keeps every worker on the timer.
  - HTML timers take whole milliseconds, so the clock's cumulative
    schedule comes out as intervals of 17, 17 and 16 ms, about 16.02,
    17.02 and 17.02. That median is 17 ms, but the mean is 16.67 ms:
    60.0 Hz.
- On Firefox the GPU worker's `requestAnimationFrame` works, and the
  clock follows display frames, as the kernel worker's does.
- The kernel worker on Chromium follows display frames (it is started by
  the page), hence its exact 16.67 ms. On WebKit it runs from the same
  timer, and its intervals spread more (16.5 / 18.6 ms median / p95).

So there was no clock defect, only a misread statistic. The spec now
records the clock's rate from the vblank sequence numbers the flips carry
and checks it:

- `hz` counts every vblank the kernel saw over the run.
- `periodHz` is the clock's own period: the mean time per vblank over
  flip intervals shorter than 1.5 periods.
- `framesLost` counts the intervals left out of `periodHz`.

The spec asserts that the GPU worker's `periodHz` is 60 ± 0.5 Hz.

Run 2026-11-30 on the same engines, at load average 12-14. Raw
results: `.context/s5t9/measurements/pacing-<engine>.json`, and the
Firefox run below that lost frames,
`.context/s5t9/measurements/pacing-firefox-load12-frames-lost.json`.

| Engine | GPU worker clock | `hz` / `periodHz` / `framesLost`, GPU worker | Same, kernel worker | Flip interval mean / median / p95, GPU worker |
|---|---|---|---|---|
| Firefox 155.0 | display frames | 60.000 / 60.001 / 0 | 60.001 / 60.006 / 0 | 16.82 / 16.66 / 16.78 |
| WebKit 26.6 | timer | 59.984 / 59.984 / 0 | 60.010 / 60.010 / 0 | 16.67 / 17.02 / 17.12 |
| Chromium 153 | timer | 59.997 / 59.997 / 0 | 60.003 / 60.003 / 0 | 16.67 / 17.02 / 17.06 |

A flip interval over 20 ms with no lost vblank, such as Firefox's one
33 ms interval here, is a flip the program issued too late for the next
vblank, not a slow clock.

**A known load effect.** Where the clock follows display frames, a frame
the worker never receives is not a vblank. VblankClock was designed that
way, so a display slower than 60 Hz gives one vblank per frame it shows.
Under heavy load that costs vblanks, on Firefox in either worker:

- In one run at load 12, the GPU worker's per-vblank call had a p95 of
  17.5 ms, against 2.8 ms in quieter runs. That run lost 15 of 109
  frames, so `hz` was 59.07 while `periodHz` stayed at 60.
- In another run, the kernel worker's clock fell to 56.1 Hz.

Timer-driven clocks absorb a late timer in their cumulative schedule, so
they lose no vblanks this way. This is a property of the shared clock's
display-following mode, and is not specific to the GPU worker.

