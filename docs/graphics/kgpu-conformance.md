# kgpu dEQP conformance record

What upstream dEQP-GLES2 reports for the Rust GL driver (`crates/kandelo-gl`)
on the kgpu stack. The executable is the
[`graphics-cts-kgpu`](../../packages/registry/graphics-cts-kgpu/README.md)
package: the pinned VK-GL-CTS revision `a119e62de3bb38dae67f05abee8acd011e0c729c`,
linked to `libkandelo_gl.a`, on a surfaceless/pbuffer platform, run in a
trusted memory group with the kgpu GPU worker. The case inventory and its
accounting are the same as the legacy stack's
([conformance consumers](conformance-testing.md)). Only results listed here
were run; nothing is inferred for an engine or family that is not listed.

Each run is one command per family and engine:

```sh
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh gles2 <engine> <family> --stack kgpu
```

The runner passes upstream's `--deqp-surface-type=pbuffer
--deqp-gl-config-name=rgba8888d24s8ms0` (a 512x512 RGBA8888 pbuffer with
depth 24 and stencil 8). A crash is attributed to the open case and the
chunk resumes after it in a fresh kernel, up to `KANDELO_CTS_MAX_ATTEMPTS`
attempts (default 8).

## Current results

Run 2026-11-28 at commit `66a9773d00` (framebuffers and renderbuffers), on
Firefox 155.0 (Playwright, headless). Artifacts: `deqp-gles2` `7fe8c16a…`
(16,196,320 B), kernel `4fdd19a4…`, GPU executor `87197271…`, data
`fdfc40b9…`, `libkandelo_gl.a` `949cf8f0…` (946,246 B). Every run used the
default 100-case chunks with `KANDELO_CTS_MAX_ATTEMPTS=60`. Chromium and
WebKit were not run for these families.

| Family | Engine | Cases | Pass | Fail | NotSupported | Crash | Missing |
|---|---|---:|---:|---:|---:|---:|---:|
| `functional.fbo.api` | Firefox | 20 | 20 | 0 | 0 | 0 | 0 |
| `functional.fbo.completeness` | Firefox | 372 | 303 | 0 | 69 | 0 | 0 |
| `functional.state_query.fbo` | Firefox | 3 | 3 | 0 | 0 | 0 | 0 |
| `functional.state_query.rbo` | Firefox | 4 | 4 | 0 | 0 | 0 | 0 |
| `functional.negative_api.buffer` (whole group) | Firefox | 19 | 19 | 0 | 0 | 0 | 0 |
| `functional.state_query` (all nine groups) | Firefox | 396 | 364 | 0 | 0 | 32 | 0 |
| `functional.negative_api.state` | Firefox | 31 | 20 | 0 | 0 | 11 | 0 |

Every row but `functional.state_query` is that group's cases selected by
name, since the runner's families are one level up (`functional.fbo`
also holds render cases, which need shaders).

No case fails. The 69 NotSupported cases are all
`completeness.attachment_combinations`: 81 combinations of none,
renderbuffer and texture at color 0, the other color points, depth and
stencil, of which upstream runs the 12 that core GLES 2.0 can express. It
refuses the rest with NotSupportedError: more than one color attachment
needs `GL_NV_fbo_color_attachments`, and a depth or stencil texture needs
`GL_OES_depth_texture` or `GL_OES_texture_stencil8`, none of which the
driver exposes. All 12, `exists_supported`, every `renderable` case and
both `size` cases pass.

Completeness is reported per §4.4.5, as the
[architecture](../architecture.md) describes (userspace driver,
framebuffer objects). Two choices are visible in these results:

- **RGBA and RGB textures of bytes are incomplete attachments.** Table 4.5
  lists only renderbuffer formats; dEQP, after Khronos bug 7333, takes
  the unsized RGBA/4444, RGBA/5551 and RGB/565 textures as
  color-renderable and requires RGBA/UNSIGNED_BYTE and RGB/UNSIGNED_BYTE
  textures to be incomplete unless `GL_OES_rgb8_rgba8` is exposed. The
  driver follows that. Programs that render into byte textures, which is
  most GLES 2 programs that render to textures, need that extension;
  WebGL 2 renders to RGBA8 and RGB8, so exposing it is possible.
- **Depth and stencil attached together are `FRAMEBUFFER_UNSUPPORTED`.**
  WebGL 2 makes different depth and stencil images unsupported, and no
  GLES 2.0 format is both, so the driver reports every such framebuffer
  unsupported, which §4.4.5 allows and dEQP accepts.

`negative_api.buffer.read_pixels`, which failed at `ce8edac302`, passes:
`glReadPixels` with `LUMINANCE` or `LUMINANCE_ALPHA` is now
`GL_INVALID_OPERATION` (Ruling S14). Its renderbuffer, attachment and
storage cases, which crashed in unimplemented functions, pass.

`functional.state_query` by group: boolean 48/48, floats 27/27, integers
249/252, string 5/5, texture 16/16, shader 10/39, buffer_object 2/2, fbo
3/3, rbo 4/4. Against the buffers run, ten more pass: `fbo` 3, `rbo` 4
and the three `renderbuffer_binding_*` integer cases. In
`negative_api.state`, `get_framebuffer_attachment_parameteriv`,
`get_renderbuffer_parameteriv` and `is_renderbuffer` now pass.

Every remaining crash is the driver's loud abort in a shader or program
function, which slice 4 implements (plan decision D3):

| Function not implemented yet | Crashed cases | Owner |
|---|---:|---|
| `glCreateShader` | 14 (`state_query`), 3 (`negative_api.state`) | slice 4 |
| `glCreateProgram`, `glIsProgram` | 6 + 5 + 2 | slice 4 |
| `glGetShaderPrecisionFormat` | 12 + 1 | slice 4 |

Framebuffer objects also clear and read on a real renderer in
`apps/browser-demos/test/kgpu-egl-clear.spec.ts`
(`programs/kgpu-egl-fbo.c`), which dEQP's `fbo.api` and `completeness`
families do not do: they only check errors, queries and statuses.

Evidence for these runs is kept in `.context/s3t6-kgpu-cts/` of the
producing worktree (selector lists, the run script, and each run's summary
and per-case table).

### Results with buffers

Run 2026-11-28 at commit `ce8edac302` (buffer objects), on Firefox 155.0,
with the same settings. `functional.state_query.buffer_object` passed
2/2. The other three rows are superseded above:
`functional.negative_api.buffer` gave 13 Pass, 1 Fail
(`read_pixels`, the Ruling S14 defect) and 5 Crash (renderbuffer and
attachment functions); `functional.state_query` 354 Pass and 42 Crash;
`functional.negative_api.state` 17 Pass and 14 Crash. Evidence is in
`.context/s3t4-kgpu-cts/`.

### Results with textures

Run 2026-11-28 at commit `ef45488507` (textures and formats), on Firefox
155.0 and Chromium 153.0.8010.12 (Playwright, headless), with 25-case
chunks and `KANDELO_CTS_MAX_ATTEMPTS=60` (Chromium: the defaults). These
families were not rerun with buffers.

| Family | Engine | Cases | Pass | Fail | NotSupported | Crash | Missing |
|---|---|---:|---:|---:|---:|---:|---:|
| `dEQP-GLES2.info.*` (6 one-case families) | Firefox | 6 | 6 | 0 | 0 | 0 | 0 |
| `dEQP-GLES2.info.*` | Chromium | 6 | 6 | 0 | 0 | 0 | 0 |
| `functional.prerequisite` | Firefox | 3 | 3 | 0 | 0 | 0 | 0 |
| `functional.prerequisite` | Chromium | 3 | 3 | 0 | 0 | 0 | 0 |
| `functional.implementation_limits` | Firefox | 16 | 16 | 0 | 0 | 0 | 0 |
| `functional.negative_api.texture` | Firefox | 134 | 125 | 0 | 9 | 0 | 0 |
| `functional.state_query.texture` | Firefox | 16 | 16 | 0 | 0 | 0 | 0 |
| `functional.negative_api.shader.use_program` | Firefox | 1 | 0 | 0 | 0 | 1 | 0 |

The nine NotSupported cases are `compressedtexsubimage2d_*`, which
upstream skips with "No suitable compressed formats found": the driver has
none (`GL_NUM_COMPRESSED_TEXTURE_FORMATS` is 0). That run's
`functional.state_query` (345 Pass, 51 Crash) and `negative_api.state` (15
Pass, 16 Crash) are superseded above; their 11 buffer aborts
(`glGenBuffers`, `glIsBuffer`) are gone.

The per-case state reset succeeds: every case ends with upstream's
`glu::resetState`, and every passing case above passed it. It encodes no
texture record, since the default textures already hold the reset's 0x0
images and initial parameters in the executor's view, and no buffer
record, since it only binds buffer 0.

The checks of Task 2 choices: the stencil-mask read-backs (`state_query.
integers.stencil_*writemask*` and `*value_mask*`, all three Get forms)
and the scissor box at first make-current (`state_query.
integers.scissor_box_*`) pass. `glUseProgram(n)` answering
`GL_INVALID_VALUE` is not reached: `negative_api.shader.use_program`
aborts first in `glCreateShader`. That case also expects `GL_INVALID_OPERATION` for a
shader name, which slice 4 must give once shader objects exist.

### Earlier results

At commit `c867ca1bb2` (before textures), every `info`,
`functional.prerequisite` and `functional.implementation_limits` case
crashed in `glu::resetState`'s `glTexImage2D`, so no verdict survived
(Firefox 155.0: 6, 3 and 16 crashes). Each case's partial log showed its
body had run with sane values; that record is in this file's history.

## Known gaps

These are open limits of the stack or of this record, not results.

- **Stream retention is bounded by polling, not capped.** The driver keeps
  each submitted stream and upload staging copy until it retires. A flush
  holding eight streams, or more than 16 MiB of staging, polls the oldest;
  a context that is kept but never flushed again holds up to seven
  (`RECLAIM_AT - 1`) until a wait, a flush or its destroy. A context
  destroyed with unretired work is not leaked: it waits on the driver's
  retiring list until its work retires, then is freed and destroyed
  (ruling S13, [architecture](../architecture.md), command buffers).
- **The per-flush poll cost is unmeasured.** Past eight held streams each
  flush makes one zero-timeout `kgpu wait`. No benchmark has measured it.
- **WebKit is not run yet.** Each runner attempt provisions the memory
  group's whole 1 GiB backing up front on JavaScriptCore
  ([`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`](../../tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/entry.md)),
  and whether repeated attempts fit WebKit's reservation budget is
  untested. Slice 3's last task runs WebKit.
- **Executor routing on WebKit.** The runner serves the GPU executor
  module through Playwright's `page.route`. Chromium's `info` and
  `prerequisite` runs above show it works there; WebKit is not run.

## Defects found and fixed

- **The runner timed long chunks out at once** (fixed in `d3e39a1b14`). A
  chunk's Playwright timeout was its per-attempt ceiling times
  `KANDELO_CTS_MAX_ATTEMPTS`: with 100-case chunks and 60 attempts,
  3,607,320,000 ms, past the 2^31 - 1 ms a JavaScript timer holds, so the
  timer fired at once and every case was counted Missing. The texture
  runs used 25-case chunks to stay below it. The timeout is now bounded
  (`ctsChunkTimeoutMs`); the buffer runs above used 100-case chunks with 60
  attempts.
- **A submitted stream was overwritten before the GPU read it** (fixed in
  `c867ca1bb2`). The first Firefox run of `functional.prerequisite` reported
  `clear_color` Pass, `read_pixels` Fail and `state_reset` Pass, after
  `kandelo-gl: glFlush: GPU context lost`. The executor had faulted the
  context with `EPROTO`: its stream header said 72 record bytes over a
  148-byte stream. The GPU worker copies a stream when it drains the
  submission, and the driver reused the stream's memory for the next one at
  once. Those two passes were not real. A lost context turns every later
  call into a no-op, so the state reset never ran. The driver now keeps each
  stream until it retires ([architecture](../architecture.md), userspace
  driver, command buffers). After the fix the same family crashes at the
  texture reset above, with the context live.

Evidence for these runs is kept in `.context/s3t3-kgpu-cts/` of the
producing worktree (summary, per-chunk records and QPA logs).
