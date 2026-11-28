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

Run 2026-11-28 at commit `ef45488507` (textures and formats), on Firefox
155.0 and Chromium 153.0.8010.12 (Playwright, headless). Artifacts:
grouped `deqp-gles2` `334a3168…`, ordinary `deqp-gles2` `661c56d9…`,
kernel `292bdf72…`, GPU executor `a05c7697…`, data `fdfc40b9…`. Every run
used `KANDELO_CTS_CHUNK_SIZE=25` and `KANDELO_CTS_MAX_ATTEMPTS=60` (the
runner gap below), except Chromium's, which used the defaults. WebKit was
not run.

| Family | Engine | Cases | Pass | Fail | NotSupported | Crash | Missing |
|---|---|---:|---:|---:|---:|---:|---:|
| `dEQP-GLES2.info.*` (6 one-case families) | Firefox | 6 | 6 | 0 | 0 | 0 | 0 |
| `dEQP-GLES2.info.*` | Chromium | 6 | 6 | 0 | 0 | 0 | 0 |
| `functional.prerequisite` | Firefox | 3 | 3 | 0 | 0 | 0 | 0 |
| `functional.prerequisite` | Chromium | 3 | 3 | 0 | 0 | 0 | 0 |
| `functional.implementation_limits` | Firefox | 16 | 16 | 0 | 0 | 0 | 0 |
| `functional.negative_api.texture` | Firefox | 134 | 125 | 0 | 9 | 0 | 0 |
| `functional.state_query.texture` | Firefox | 16 | 16 | 0 | 0 | 0 | 0 |
| `functional.negative_api.state` | Firefox | 31 | 15 | 0 | 0 | 16 | 0 |
| `functional.state_query` (all nine groups) | Firefox | 396 | 345 | 0 | 0 | 51 | 0 |
| `functional.negative_api.shader.use_program` | Firefox | 1 | 0 | 0 | 0 | 1 | 0 |

The `negative_api.texture` and `state_query.texture` rows are the
`negative_api.texture.*` and `state_query.texture.*` cases selected by
name, since the runner's families are one level up. The nine NotSupported
cases are `compressedtexsubimage2d_*`, which upstream skips with "No
suitable compressed formats found": the driver has none
(`GL_NUM_COMPRESSED_TEXTURE_FORMATS` is 0).

`functional.state_query` by group: boolean 48/48, floats 27/27, integers
240/252, string 5/5, texture 16/16, shader 9/39, buffer_object 0/2, fbo
0/3, rbo 0/4.

**No case fails.** Every crash is the driver's loud abort in a function
that a later task implements (plan decision D3), and each one names it:

| Function not implemented yet | Crashed cases | Owner |
|---|---:|---|
| `glCreateShader` | 14 (`state_query`), 3 (`negative_api.state`), 1 (`use_program`) | slice 4 |
| `glCreateProgram`, `glIsProgram` | 6 + 7 | slice 4 |
| `glGetShaderPrecisionFormat` | 12 + 1 | slice 4 |
| `glGenBuffers`, `glIsBuffer` | 9 + 2 | buffers task |
| `glGenRenderbuffers`, `glIsRenderbuffer` | 7 + 2 | framebuffers task |
| `glFramebufferTexture2D`, `glGetFramebufferAttachmentParameteriv` | 3 + 1 | framebuffers task |

The per-case state reset now succeeds: every case ends with upstream's
`glu::resetState`, and every passing case above passed it. It encodes no
texture record, since the default textures already hold the reset's 0x0
images and initial parameters in the executor's view.

The checks of Task 2 choices: the stencil-mask read-backs (`state_query.
integers.stencil_*writemask*` and `*value_mask*`, all three Get forms)
and the scissor box at first make-current (`state_query.integers.
scissor_box_*`) pass. `glUseProgram(n)` answering `GL_INVALID_VALUE` is
not reached: `negative_api.shader.use_program` aborts first in
`glCreateShader`. That case also expects `GL_INVALID_OPERATION` for a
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
- **Runner attempt ceiling overflows.** A chunk's deadline is its
  per-attempt ceiling times `KANDELO_CTS_MAX_ATTEMPTS`. With 100-case
  chunks and 60 attempts that is 3,607,320,000 ms, past the 2^31 - 1 ms a
  JavaScript timer holds, so Playwright timed the chunk out at once and
  counted all its cases Missing. The runs above use 25-case chunks, which
  keep the product below the limit. The runner should cap or reject it.

## Defects found and fixed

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
