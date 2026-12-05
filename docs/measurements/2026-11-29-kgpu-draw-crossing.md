# kgpu executor cost per draw, with the crossing remeasured

## Decision

The kgpu GPU executor keeps one `kgpu_backend` import call per backend
call. The slice 1 rule for changing that
([slice 1 crossing measurement](2026-11-27-kgpu-crossing.md)) requires a
batched variant that wins by more than run-to-run spread on two engines.
No batched variant was rebuilt for this remeasure, and the draw bench
shows why one would not help: the import crossing is not where a draw's
time goes.

The per-draw cost is the WebGL 2 backend's `getError` check. It reads
`getError` after every uniform upload and every draw, because that check
is what keeps one kgpu context's refused call from leaving a pending GL
error for another context. Each read is a synchronous round trip to the
browser's GPU process:

- about 31 µs on Chromium;
- about 28 µs on Firefox;
- about 7 µs on WebKit.

With a check after each of a uniform upload and a draw, those round trips
are 98% of the per-draw cost on Chromium, 98% on Firefox and 89% on
WebKit. Without them, the executor, the import crossings, the backend's
bookkeeping and the WebGL calls take 1.2 to 1.6 µs per pair.

This is a recorded performance gap, not a change. Removing or batching the
checks changes the isolation guard, so it needs a ruling. One option would
be to check once at the end of a context's run of commands, before another
context's work, instead of after each call. It would keep isolation between
contexts and give up only knowing which call in the run was refused.

## Environment

- Source: branch `t3/finish-gles3-webgpu-compat` at `69c118a056`, with the
  bench changes in this commit.
- Apple M5 Max, 48 GiB RAM, 18 cores, macOS 27.2.1.
- Playwright 1.63.0 engine builds: Firefox 155.0, WebKit 26.6 and
  Chromium 153.0.8010.12 (headless). These are Playwright's builds, not
  the shipped browsers.
- Every page was cross-origin isolated.
- The machine was shared with other sessions' jobs. The 1-minute load
  average was 6 to 14 during the runs (Firefox runs 1 and 2 at 10 to 14,
  the others at 6 to 10). This shows in Firefox's spread.
- Executor: `local-binaries/kandelo_gpu_executor32.wasm`, built by
  `crates/gpu-executor/build-wasm.sh`, unchanged since slice 4b Task 6c.

## Method

`apps/browser-demos/test/kgpu-crossing-bench.spec.ts` (tagged `@slow`)
has two tests. Run them with:

```bash
cd apps/browser-demos
npx playwright test test/kgpu-crossing-bench.spec.ts --project=<engine>
```

**The clear bench is unchanged from slice 1:** 10,000 viewport-and-clear
pairs in one submit, 20,001 backend calls, the median of 20 timed
repetitions after 3 warm-ups. It uses stub imports for everything but the
clear path.

**The draw bench is new.** It runs the real executor through the GPU
worker's own import table (`GpuShell`, exported from
`host/src/kgpu/gpu-worker.ts` for this). So the copies that the uniform and
draw-state imports make are part of the cost. A group memory holds the
vertex data, the GLSL ES 3.00 sources and the interface table that the
setup submission names.

- **Setup.** A 4x4 surface, one triangle in a vertex buffer, and a program
  with one `vec4` color uniform.
- **Timed submit.** 5,000 pairs of `UniformData` (the color, alternating
  between two values) and `Draw` (the triangle, over the whole surface).
  That is the shape a sprite or tile renderer submits.
- **Variants.** Four, each in its own executor instance and WebGL
  context, interleaved repetition by repetition:
  - uniform and draw pairs;
  - draws alone;
  - each of those with the renderer's `getError` replaced by one that
    answers `NO_ERROR` without asking the GPU process. That replacement
    exists only to measure what the checks cost.
- **Timing.** The submit alone (`ge_handle`), and the submit plus the 4x4
  readback that follows it ("drained").
  - Without a synchronous `getError`, the draws' work is still queued in
    the GPU process when the submit returns, and the readback waits for it.
  - With one, the submit has already waited.
  - So only the drained figures compare the variants fairly, and they are
    the ones reported. The readback also checks that every pixel is the
    last draw's color.
- **The fixed-function key.** It is timed alone in the page: the 14 words,
  `encodeDrawState`'s 31 words and the 45-word comparison that
  `prepareDraw` makes per draw, a million times.
  - This is a replica of private backend code, using the exported
    `encodeDrawState`, so it is an estimate.
  - The state compared is unchanged, as in the draw bench, so the WebGL
    state calls it guards are not made.
- **Runs.** Each engine ran 3 times, one Playwright run at a time:
  Firefox, then WebKit, then Chromium. Firefox ran 2 more times once the
  load fell. Spread is the range of the per-run medians.

## Results

### Per draw

Median nanoseconds per uniform and draw pair, drained. Each cell is one
run's median of 20 repetitions.

| Engine | Run | Pair | Pair, no `getError` | Draw alone | Draw alone, no `getError` |
|---|---|---:|---:|---:|---:|
| Firefox 155.0 | 1 | 113,242 | 1,810 | 51,404 | 938 |
| Firefox 155.0 | 2 | 104,204 | 1,764 | 55,836 | 898 |
| Firefox 155.0 | 3 | 59,628 | 1,392 | 28,422 | 800 |
| Firefox 155.0 | 4 | 54,870 | 1,448 | 27,456 | 778 |
| Firefox 155.0 | 5 | 56,150 | 1,426 | 27,304 | 756 |
| WebKit 26.6 | 1 | 16,976 | 1,612 | 10,230 | 1,282 |
| WebKit 26.6 | 2 | 14,074 | 1,636 | 8,206 | 1,282 |
| WebKit 26.6 | 3 | 14,416 | 1,666 | 8,342 | 1,272 |
| Chromium 153 | 1 | 63,848 | 1,174 | 32,226 | 899 |
| Chromium 153 | 2 | 64,197 | 1,179 | 32,051 | 891 |
| Chromium 153 | 3 | 67,455 | 1,187 | 32,778 | 905 |

Summary, as the median of the run medians (spread):

| Engine | Pair | Pair, no `getError` | One `getError`, from the draws alone | `getError` share of a pair |
|---|---:|---:|---:|---:|
| Firefox | 59,628 ns (58,372) | 1,448 ns (418) | 27.6 µs | 97.6% |
| WebKit | 14,416 ns (2,902) | 1,636 ns (54) | 7.1 µs | 88.7% |
| Chromium | 64,197 ns (3,607) | 1,179 ns (13) | 31.3 µs | 98.2% |

- **One `getError`** is the draws-alone figure minus the same without the
  check. The pairs give the same within the spread: (pair − pair without
  the check) / 2 is 29.1, 6.4 and 31.5 µs.
- **Firefox's spread** comes from runs 1 and 2, which ran at a load of 10
  to 14. Runs 3 to 5 are within 5,000 ns of each other, and the median of
  all five is run 3's, so the Firefox figures are those of the quieter
  runs; the loaded runs only widen the spread.
- **The uniform upload without its check** costs the pair minus the draw,
  both without `getError`: 648 ns on Firefox, 354 ns on WebKit and 280 ns
  on Chromium.

### The fixed-function key

Nanoseconds per key, built and compared, as the median of the run medians:

| Engine | Key | Share of a draw without `getError` |
|---|---:|---:|
| Firefox | 135 | 17% of 800 ns |
| WebKit | 53 | 4% of 1,282 ns |
| Chromium | 55 | 6% of 899 ns |

It is small next to `getError`, and with the checks in place it is under
1% of a draw on every engine.

### The clear bench

Median nanoseconds per backend call:

| Engine | Runs | Median of medians (spread) | Slice 1 (2026-11-27) |
|---|---|---:|---:|
| Firefox | 170, 195, 141, 133, 148 | 148 (62) | 69 (5) |
| WebKit | 406, 406, 416 | 406 (10) | 195 (9) |
| Chromium | 100, 95, 102 | 100 (7) | 69 (0) |

The clear path costs more per call than in slice 1: 1.4 to 2.1 times as
much. Since slice 1 the backend has gained the GL-wide binding record that
every bind goes through (slice 4b Task 3 review, ruling F9), and its
contexts now hold framebuffer, texture and buffer state. The machine was
also under load this time, which it was not for slice 1. Which of those
accounts for the change was not measured. On
WebKit, where the spread is small, the increase is about 210 ns per call.

## What this does not show

- **No batched variant ran**, so this does not show what batching itself
  would gain. It shows that batching the import crossings cannot remove a
  synchronous `getError` per call.
- **Only draws and uniform uploads ran.** Texture uploads, buffer uploads
  and the other calls the backend checks were not measured. Each of them
  makes one `getError` too.
- **Per call on one machine.** These are not frame times. A real
  application's draws vary in the work each one asks of the GPU, which
  these 16-pixel triangles do not.
- **The page's thread, not the GPU worker.** The worker adds ring
  transport and the stream copy, which this excludes.
- **No native Safari, Chrome or Firefox, and no iOS or Android.**
