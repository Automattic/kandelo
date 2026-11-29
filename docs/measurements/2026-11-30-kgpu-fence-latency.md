# kgpu fence-signal latency

## What this measures

Since slice 5 Task 1, a kgpu submission retires when the GPU has
completed it (kernel-executor protocol 2, ruling F13). At the end of each
pump the GPU worker fences the batch with WebGL `fenceSync`, flushes, and
polls the fence: once after the pump, then on its own `setTimeout(…, 1)`
chain, because WebGL updates a sync's status only between tasks (WebGL 2.0
§5.15). That wait is now part of every `glFinish` and every kernel wait on
a submission that does not end in a readback.

A batch whose last command is a synchronous readback (`ReadPixels`, or a
`BufferRead` that read) gets no fence and retires at the flush (review
I2). This measurement checks that such a batch pays no task hop, and
records what a fenced batch pays on each engine.

## Method

`apps/browser-demos/test/kgpu-crossing-bench.spec.ts`, test
`kgpu fence latency @slow`:

- The real GPU worker (`host/src/kgpu/gpu-worker.ts`) runs as a module
  Worker over the engine's WebGL 2 on an OffscreenCanvas. Its
  `requestAnimationFrame` and `cancelAnimationFrame` are deleted from the
  whole prototype chain before the shell loads, so no frame callback can
  be what advances sync status. The spec asserts the worker saw
  `requestAnimationFrame` as `undefined`.
- The page plays `KgpuHost`: it pushes records into the submission ring,
  rings the doorbell, and pops completions.
- One context with a 4x4 surface submits 200 one-submit batches, waiting
  for each `Retired` before the next.
  - `clear`: a clear alone, so the batch is fenced.
  - `clear+read`: a clear and a 4x4 `ReadPixels`, so the batch retires at
    the flush. The readback is checked (51 102 153 255).
- The worker wraps its shell's executor exports. "Latency" is from the
  `ge_flush` that ends the pump which ran the submit to the shell's push
  of its `Retired` into the completion ring. "Round trip" is the page's
  time from pushing the record to popping the `Retired`.

Run 2026-11-29 on Playwright headless Firefox 155.0, WebKit 26.6 and
Chromium 153.0.0.0 (macOS, Apple GPU), one engine at a time, on a shared
machine. The executor is `kandelo_gpu_executor32.wasm` built from this
change.

## Results

Milliseconds over 200 samples each.

| Engine | `clear` latency median / p95 (min-max) | `clear` round trip median / p95 | `clear+read` latency median / p95 (max) | `clear+read` round trip median / p95 |
|---|---|---|---|---|
| Firefox 155.0 | 6.06 / 12.08 (4.56-12.14) | 6.14 / 12.14 | 0 / 0.02 (0.02) | 0.32 / 0.70 |
| WebKit 26.6 | 1.54 / 1.56 (1.02-1.60) | 1.64 / 1.72 | 0 / 0.02 (0.02) | 0.32 / 0.34 |
| Chromium 153 | 3.03 / 4.06 (2.54-4.40) | 3.06 / 4.09 | 0 / 0.005 (0.01) | 0.275 / 0.575 |

An earlier Firefox run of the same test gave 6.08 / 12.1 and 0 / 0.02,
so the figures repeat within a few hundredths of a millisecond.

## Findings

- **A readback batch pays no task hop.** On every engine the `Retired`
  is pushed within 0.02 ms of the flush, in the same task, and the whole
  round trip through both rings stays under 1 ms.
- **A fenced batch pays a few milliseconds.** Median 1.5 ms on WebKit,
  3 ms on Chromium and 6 ms on Firefox, with a Firefox tail to 12 ms. This
  is now the floor of a `glFinish` after rendering. The Firefox spread
  looks like a few 4 ms poll ticks. A likely cause is the HTML timer
  rule: a `setTimeout` nested more than five levels deep is clamped to at
  least 4 ms (HTML "timer initialisation steps"), so the shell's
  `setTimeout(…, 1)` poll chain cannot poll faster than every 4 ms after
  its first few hops. Whether that clamp or the engine's sync update sets
  the spread was not measured.
- **Without the flush, Firefox never signals.** Before the backend called
  `gl.flush()` after `fenceSync`, every fenced batch on Firefox 155 waited
  until the test timed out (3 minutes), in this test and in the two older
  crossing benches. ES 3.0.6 §5.2.2 allows an unflushed fence never to
  signal. WebKit and Chromium were not run without the flush. The WebGL 2
  test double now models the rule (`host/test/support/kgpu-webgl2-double.ts`).

## Not measured

- A worker that is busy, or a page in a background tab, where timer
  clamping could lengthen the poll chain.
- Batches with real GPU load; these clears finish at once.
- Node, whose WebGL 2 is the embedder's (the test double in this
  repository).
