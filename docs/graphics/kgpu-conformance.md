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

Run 2026-11-28 on Firefox 155.0 (Playwright, headless), at the tree of
commit `c867ca1bb2` plus the runner and package changes committed with this
record (the commit that adds this file). Artifacts: grouped `deqp-gles2`
`aeb22f08…`, ordinary `deqp-gles2` `917a6c42…`, kernel `e3ea1982…`, GPU
executor `dae0a8f4…`, data `fdfc40b9…`. Chromium and WebKit were not run.

| Family | Cases | Pass | Fail | NotSupported | Crash | Missing |
|---|---:|---:|---:|---:|---:|---:|
| `dEQP-GLES2.info.*` (6 one-case families) | 6 | 0 | 0 | 0 | 6 | 0 |
| `dEQP-GLES2.functional.prerequisite` | 3 | 0 | 0 | 0 | 3 | 0 |
| `dEQP-GLES2.functional.implementation_limits` | 16 | 0 | 0 | 0 | 16 | 0 |

`implementation_limits` ran with `KANDELO_CTS_MAX_ATTEMPTS=20`, so each of its
16 crashes is attributed. With the default 8, eight cases are Missing
(`not run: resume limit reached`).

**Every crash has one cause, in a later slice-3 area: textures.** When each
case ends, upstream's `TestCaseWrapper::deinit` runs `glu::resetState`, which
calls `glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA, 0, 0, 0, …, NULL)` and
`glTexParameteri` on the default 2D and cube-map textures. The driver does
not model textures until the textures and formats task, so it writes
`kandelo-gl: glTexImage2D not implemented` and aborts (exit 134, plan
decision D3). dEQP writes a case's result record only after `deinit`, so no
verdict survives, however the case's own body went.

What each case reached before that abort, from its partial QPA log (these
are observations, not verdicts):

- `info.vendor` logged `Kandelo`, `info.renderer` `kandelo-gl (WebGL 2)`,
  `info.version` `OpenGL ES 2.0 kandelo-gl` and
  `info.shading_language_version` `OpenGL ES GLSL ES 1.00`.
  `info.render_target` logged R/G/B/A 8/8/8/8, depth 24, stencil 8, 0
  samples, 512x512. `info.extensions` logged an empty extension string.
- `prerequisite.clear_color` and `prerequisite.read_pixels` logged no
  failure. `read_pixels` logs its result and reference images only when they
  differ, and it logged none. `prerequisite.state_reset` calls
  `glu::resetState` in its own body, so it aborts there.
- Every `implementation_limits` case logged its value before the abort, and
  each meets its stated minimum: aliased line width 1..1, aliased point size
  1..64, combined texture units 32, cube-map size 4096, fragment uniform
  vectors 224, renderbuffer size 4096, texture units 16, texture size 4096,
  varying vectors 15, vertex attributes 16, vertex texture units 16, vertex
  uniform vectors 256, compressed formats 0, shader binary formats 0, shader
  compiler `GL_TRUE`, subpixel bits 4.

The state-query and negative-API checks of Task 2 choices (the stencil-mask
conversions, the scissor box set at first make-current, `glUseProgram(n)`
answering `GL_INVALID_VALUE`) are in other families and were not run.

## Known gaps

These are open limits of the stack or of this record, not results.

- **Stream retention has no hard cap.** The driver keeps each submitted
  stream until it retires. A flush holding eight or more polls the oldest;
  a context that is kept but never flushed again holds up to seven
  (`RECLAIM_AT - 1`) until a wait or its destroy, and a context destroyed
  with unretired work leaks those streams by design (ruling S12,
  [architecture](../architecture.md), command buffers).
- **The per-flush poll cost is unmeasured.** Past eight held streams each
  flush makes one zero-timeout `kgpu wait`. No benchmark has measured it.
- **WebKit is not run yet.** Each runner attempt provisions the memory
  group's whole 1 GiB backing up front on JavaScriptCore
  ([`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`](../../tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/entry.md)),
  and whether repeated attempts fit WebKit's reservation budget is
  untested. Slice 3's last task runs WebKit.
- **Executor routing on Chromium and WebKit.** The runner serves the GPU
  executor module through Playwright's `page.route`. Only Firefox runs are
  recorded below unless an engine is named.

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
