# CHROMIUM-READ-USAGE-SHADOW-COPY

Status: confirmed on Playwright Chromium 159.0.8154.6, macOS. Not filed
upstream.

## Defect

Chromium keeps readback copies of buffers whose usage is `STREAM_READ`,
`STATIC_READ` or `DYNAMIC_READ` and updates them at fences. Two results
contradict OpenGL ES 3.0.6, where usage is a performance hint that does
not constrain how a buffer is used (§2.10.2) and `FenceSync` and `Flush`
raise no error for any buffer's state (§4.1.2, §5.2):

- After a buffer bound to `ELEMENT_ARRAY_BUFFER` is given a READ usage, a
  later `fenceSync` and `flush` leave `INVALID_OPERATION` that no call the
  page made caused. It is read after the flush or at the next `getError`,
  depending on when the GPU process does the work.
- When an array buffer with a READ usage is fenced, written, fenced again
  and then stored smaller by `bufferData`, the GPU process logs
  "glMapBufferRange: Mapped range does not fit into buffer dimensions",
  restarts ("unrecoverable error"), and every WebGL context is lost.

The same sequences with a drawing usage are clean.

## Why Kandelo is affected

The GPU executor stores each guest `glBufferData` into WebGL storage (one
twin per kind of binding WebGL 2 allows) and inserts a WebGL fence after
each batch, in device work whose check drains GL's error flags. The stray
flag faulted the device, and the GPU process crash lost every context;
Chromium then refuses new WebGL 2 contexts in the realm. dEQP-GLES3
`functional.buffer.write.random.*` cases choose READ usages and resize
buffers, and lost their contexts along with every later case of the run.

## Workaround and its cost

`webgl_usage` in `crates/gpu-executor/src/lib.rs` gives WebGL the drawing
usage of the same frequency (`STATIC_READ` becomes `STATIC_DRAW`) in every
store and twin seed. The guest still sees its own usage: the driver answers
`BUFFER_USAGE` from its state, and usage changes no GL behavior. Readback
(`getBufferSubData`) is correct with any usage; what is given up is
Chromium's acceleration of it for READ buffers. No time is measured or
claimed. All engines get the mapping, since the hint has no observable
effect.

## Evidence

- In the dEQP run, `checkEachCall` mode drained every backend call clean;
  instrumenting the fence path showed `getError` clean after `fenceSync`
  and `INVALID_OPERATION` after `flush`, in the batch whose only new state
  was `bufferData(…, STATIC_READ)` on an element twin.
- A probe page over targets (`ELEMENT_ARRAY_BUFFER`, `ARRAY_BUFFER`,
  `COPY_READ_BUFFER`), the READ, DRAW and COPY usages and several sizes
  raised the stray flag for exactly the element-array buffers with a READ
  usage.
- With only the element-array buffers mapped, dEQP cases 4, 7 and 8 still
  lost the context. Chromium's log (`--enable-logging=stderr`) showed the
  "READ-usage buffer was written, then fenced, but written again" warning,
  then the `glMapBufferRange` error and the GPU process restart, after a
  buffer was stored smaller than before.
- Both effects depend on when the GPU process runs, so `repro/repro.html`
  repeats each sequence up to 30 rounds in a fresh context. On 2026-12-08
  it reproduced in five Chromium 159.0.8154.6 runs: the stray flag by round
  2 and the loss by round 2. Its controls (the same sequences with
  `STATIC_DRAW`, 30 rounds each) stayed clean. Firefox 159.0 and WebKit
  27.2 (macOS) did not reproduce either effect.
- Single unlooped attempts reproduced in some runs and not others.
- Chromium's `RENDERER` string is "WebKit WebGL", so the backend (ANGLE on
  Metal is the macOS default) is not established.

## Why this is not a Kandelo defect

`repro/repro.html` imports no Kandelo code. It makes ordinary WebGL 2
buffers, stores bytes, inserts fences and flushes, and reads `getError`
and the context-lost state. Each control differs from its defect case only
in the usage.

## Draft upstream report

Not filed. Title: WebGL2 READ-usage buffers: fences raise a stray
INVALID_OPERATION (element arrays) and a smaller re-store crashes the GPU
process.

Product/component: Chromium, Blink>WebGL and the GPU command buffer
(readback shadow copies). Steps: open `repro/repro.html`. Expected: no GL
error and no context loss in any case. Actual: the element-array case
reads `INVALID_OPERATION` (1282) and the shrinking case loses the context
(the GPU process restarts after "glMapBufferRange: Mapped range does not
fit into buffer dimensions"); the `STATIC_DRAW` controls are clean.
Reproduces on Playwright Chromium 159.0.8154.6, macOS. A person should
confirm on stable Chrome and another OS before filing; reports are
human-only.

## Removal criteria

When released Chrome versions that Kandelo supports no longer reproduce
`repro/repro.html`, delete the tagged mapping in `webgl_usage` (pass the
guest's usage to WebGL) and update the expectations in
`read_usages_reach_webgl_as_drawing_usages` and
`pack_reads_land_in_the_other_twin`, then rerun dEQP-GLES3
`functional.buffer` on Chromium.
