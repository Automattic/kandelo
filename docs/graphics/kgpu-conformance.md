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

### Slice 4b Task 3: uniforms (Firefox only)

Run 2026-11-28 at commit `f337b01167` (slice 4b Task 3: `glUniform*`,
`glUniformMatrix*` and `glGetUniform*` modeled per executable), on
Playwright headless Firefox, 25-case chunks, `KANDELO_CTS_MAX_ATTEMPTS=60`.
Artifacts: `deqp-gles2` `7798a662…` (16,898,149 B), kernel `4acf95a6…`,
GPU executor `9b0ffccd…`, `libkandelo_gl.a` `e2dfa841…` (1,639,852 B).
The rendering families still need draws (Task 5), so only the uniform
query groups of `functional.uniform_api.value` were selected
(`initial.get_uniform`, `assigned.by_pointer.get_uniform`,
`assigned.by_value.get_uniform`), with the families whose crashes were
uniform stubs in slice 4a.

| Family | Cases | Firefox P / F / NS / C |
|---|---:|---|
| `functional.negative_api.shader` | 36 | 36 / 0 / 0 / 0 |
| `functional.uniform_api.value.*.get_uniform` | 516 | 516 / 0 / 0 / 0 |
| `functional.state_query.shader` | 39 | 39 / 0 / 0 / 0 |
| `functional.negative_api.state` | 31 | 31 / 0 / 0 / 0 |
| `functional.uniform_api.info_query` | 159 | 159 / 0 / 0 / 0 |
| **Total** | 781 | 781 / 0 / 0 / 0 |

No case timed out or went missing. Every slice 4a crash in these families
(the 19 `negative_api.shader.uniform*`, the 6
`state_query.shader.uniform_value_*` and the two
`negative_api.state.get_uniform{f,i}v`) now passes. WebKit and Chromium
were not run for this task, nor the `render` groups of
`uniform_api.value`, `basic_array_assign_*` or `unused_uniforms`.

### Slice 4a acceptance

Slice 4a's acceptance run, 2026-11-28 at commit `7f8c56a00b` (slice 4a:
the GLES2 shader and program API on the driver's own GLSL ES 1.00 front
end, with the Task 5 review's fixes), on Playwright 1.63.0 headless:
Firefox 155.0, WebKit 26.6 (`webkit-2359`) and Chromium 153.0.8010.12,
one engine at a time. Artifacts: `deqp-gles2` `61b1e75e…` (16,717,198 B;
`af73017d…` as converted for the memory group), kernel `d409c084…`, GPU
executor `045821a5…`, data `fdfc40b9…`, `libkandelo_gl.a` `5dc3ff31…`
(1,467,482 B). `KANDELO_CTS_MAX_ATTEMPTS=60` throughout; the first six
rows used 25-case chunks, so that families crashing case by case finish,
and the rest slice 3's default 100-case chunks. The selection is slice
4a's families plus all of slice 3's, as a regression check: 1,321 cases.

| Family | Cases | Firefox P / F / NS / C | WebKit P / F / NS / C | Chromium P / F / NS / C |
|---|---:|---|---|---|
| `functional.shader_api` | 38 | 38 / 0 / 0 / 0 | 38 / 0 / 0 / 0 | 38 / 0 / 0 / 0 |
| `functional.negative_api.shader` | 36 | 17 / 0 / 0 / 19 | 17 / 0 / 0 / 19 | 17 / 0 / 0 / 19 |
| `functional.attribute_location` | 57 | 57 / 0 / 0 / 0 | 57 / 0 / 0 / 0 | 57 / 0 / 0 / 0 |
| `functional.uniform_api.info_query` | 159 | 159 / 0 / 0 / 0 | 159 / 0 / 0 / 0 | 159 / 0 / 0 / 0 |
| `functional.state_query` (all nine groups) | 396 | 390 / 0 / 0 / 6 | 390 / 0 / 0 / 6 | 390 / 0 / 0 / 6 |
| `functional.negative_api.state` | 31 | 29 / 0 / 0 / 2 | 29 / 0 / 0 / 2 | 29 / 0 / 0 / 2 |
| `info` | 6 | 6 / 0 / 0 / 0 | 6 / 0 / 0 / 0 | 6 / 0 / 0 / 0 |
| `functional.prerequisite` | 3 | 3 / 0 / 0 / 0 | 3 / 0 / 0 / 0 | 3 / 0 / 0 / 0 |
| `functional.implementation_limits` | 16 | 16 / 0 / 0 / 0 | 16 / 0 / 0 / 0 | 16 / 0 / 0 / 0 |
| `functional.color_clear` | 19 | 19 / 0 / 0 / 0 | **12 / 7** / 0 / 0 | 19 / 0 / 0 / 0 |
| `functional.negative_api.buffer` | 19 | 19 / 0 / 0 / 0 | 19 / 0 / 0 / 0 | 19 / 0 / 0 / 0 |
| `functional.negative_api.texture` | 134 | 125 / 0 / 9 / 0 | 125 / 0 / 9 / 0 | 125 / 0 / 9 / 0 |
| `functional.negative_api.fragment` | 15 | 15 / 0 / 0 / 0 | 15 / 0 / 0 / 0 | 15 / 0 / 0 / 0 |
| `functional.fbo.api` | 20 | 20 / 0 / 0 / 0 | 20 / 0 / 0 / 0 | 20 / 0 / 0 / 0 |
| `functional.fbo.completeness` | 372 | 303 / 0 / 69 / 0 | 303 / 0 / 69 / 0 | 303 / 0 / 69 / 0 |
| **Total** | 1,321 | 1,216 / 0 / 78 / 27 | 1,209 / 7 / 78 / 27 | 1,216 / 0 / 78 / 27 |

P is Pass, F Fail, NS NotSupported and C Crash. No case timed out or went
missing on any engine. `functional.state_query` by group, the same on all
three: boolean 48/48, floats 27/27, integers 252/252, string 5/5, texture
16/16, buffer_object 2/2, fbo 3/3, rbo 4/4, shader 33/39; so
`functional.state_query.shader` is 33 Pass and 6 Crash. The
`negative_api` and `fbo` rows are those groups' cases selected by name
from the inventory, since the runner's families are one level up.

Against slice 3's acceptance (below), every slice 3 family keeps its
counts, except that the shader and program crashes are gone:
`state_query` goes from 364 Pass and 32 Crash to 390 and 6 (integers
249 to 252, shader 10 to 33), and `negative_api.state` from 20 Pass and
11 Crash to 29 and 2. The NotSupported cases are the same 78 with the
same reasons: 9 `compressedtexsubimage2d_*` "No suitable compressed
formats found", and 69 `fbo.completeness.attachment_combinations` (54
"Multiple attachments not supported", 15 "Unsupported attachment kind").

**Every crash is a slice 4b stub**, identical on all three engines. Each
is the driver's loud abort in a uniform function (decision D3):

| Function not implemented yet | `negative_api.shader` | `state_query.shader` | `negative_api.state` |
|---|---:|---:|---:|
| `glUniform1f` | 3 | 1 | 0 |
| `glUniform1fv` | 4 | 1 | 0 |
| `glUniform1i` | 3 | 3 | 0 |
| `glUniform1iv` | 4 | 0 | 0 |
| `glUniformMatrix2fv` | 5 | 1 | 0 |
| `glGetUniformfv` | 0 | 0 | 1 |
| `glGetUniformiv` | 0 | 0 | 1 |

The crashing cases are `negative_api.shader.uniform*` (19),
`state_query.shader.uniform_value_*` (6) and
`negative_api.state.get_uniform{f,i}v`. The shader and program crashes
of slice 3's run (`glCreateShader`, `glCreateProgram`, `glIsProgram`,
`glGetShaderPrecisionFormat`) are gone. No case reached a draw stub.

**WebKit `color_clear`: the same 7 failures, the confirmed JavaScriptCore
defect.** The failing cases are exactly slice 3's seven (`masked_rgb`,
`masked_rgba`, `masked_scissored_rgb`, `masked_scissored_rgba`,
`scissored_rgb`, `scissored_rgba`, `short_scissored_rgb`), each an image
comparison failure whose 512x512 result is one color, the last clear's,
as in slice 3. `State::sync_clear_state`, the function the defect
miscompiles, is unchanged since slice 3, and the registry's standalone
reproduction still reproduces on this WebKit build
([`JSC-OMG-CCMP-DROPS-OR-OPERANDS`](../../tests/runtime-workarounds/JSC-OMG-CCMP-DROPS-OR-OPERANDS/entry.md)).
The streams and driver state were not decoded again for this run, so the
attribution rests on those three facts. No other case is WebKit-only.

**`attribute_location` checks queries only.** The GLES2 variant of these
cases links and checks `glGetActiveAttrib` and `glGetAttribLocation`; it
does not draw, so it needs no slice 4b function. A first Firefox run at
`0c65f675dd` failed the eight `bind_aliasing.max_cond_*` and
`max_inactive_*` cases for `float` and `vec2`-`vec4`: they bind 32
attributes in aliased pairs to 16 locations and expect the link to
succeed, and the linker refused more than 16 active attributes.
`646fb3f215` counts the generic attribute locations the active ones take
instead, aliased bindings sharing theirs (§2.10.4, ruling E12). A Firefox
run of the slice 4a families at `646fb3f215` gave the counts above.

**The shader corpus agrees natively.** Beside these browser runs,
`kandelo-glsl`'s native tests check the front end against dEQP's own
shader corpus, `data/gles2/shaders/*.test` of the same pinned VK-GL-CTS
([architecture](../architecture.md), userspace driver). At `7f8c56a00b`
all 2,793 cases of the 19 files agree with their expected compile and
link status, with no disagreement and none unchecked, and glslang 16.6.0
agrees on the compile status of 5,577 of the 5,586 shaders; the 9 listed
in `crates/kandelo-glsl/tests/glslang-disagreements.txt` are decided by
GLSL ES 1.00.17 or dEQP in kandelo-glsl's favor. dEQP-GLES2's `shaders.*`
families render, so they run in browsers only with slice 4b.

Not run for slice 4a: the rendering families (slice 4b). Evidence:
`.context/s4at6-kgpu-cts/` of the producing worktree holds `runs.sh`, the
selectors, `summarize.py`, each engine's `summary.json`, `cases.tsv` and
log per family, the WebKit `color_clear` QPA log with `qpa_colors.py`, and
the native test logs; `.context/s4at5-kgpu-cts/` holds the first and
second Firefox runs, with the QPA log of `max_inactive_float`'s failure.

### Slice 3 acceptance

Superseded by slice 4a's run above, which repeats this selection; kept
for its notes. Slice 3's acceptance run, 2026-11-28 at commit `f2f0e5e5a9` (all of
slice 3: the state model, buffers, textures, framebuffers,
`GL_OES_rgb8_rgba8` and copies between component sizes), on Playwright
1.63.0 headless: Firefox 155.0, WebKit 26.6 and Chromium 153.0.8010.12,
one engine at a time. Artifacts: `deqp-gles2` `aa82c127…`
(16,197,444 B), kernel `fdf62d27…`, GPU executor `045821a5…` (51,576 B),
data `fdfc40b9…`, `libkandelo_gl.a` `89c884ab…` (947,654 B). Every run
used the default 100-case chunks with `KANDELO_CTS_MAX_ATTEMPTS=60`. The
selection is slice 3's: 1,031 cases.

| Family | Cases | Firefox P / F / NS / C | WebKit P / F / NS / C | Chromium P / F / NS / C |
|---|---:|---|---|---|
| `info` | 6 | 6 / 0 / 0 / 0 | 6 / 0 / 0 / 0 | 6 / 0 / 0 / 0 |
| `functional.prerequisite` | 3 | 3 / 0 / 0 / 0 | 3 / 0 / 0 / 0 | 3 / 0 / 0 / 0 |
| `functional.implementation_limits` | 16 | 16 / 0 / 0 / 0 | 16 / 0 / 0 / 0 | 16 / 0 / 0 / 0 |
| `functional.color_clear` | 19 | 19 / 0 / 0 / 0 | **12 / 7** / 0 / 0 | 19 / 0 / 0 / 0 |
| `functional.state_query` (all nine groups) | 396 | 364 / 0 / 0 / 32 | 364 / 0 / 0 / 32 | 364 / 0 / 0 / 32 |
| `functional.negative_api.state` | 31 | 20 / 0 / 0 / 11 | 20 / 0 / 0 / 11 | 20 / 0 / 0 / 11 |
| `functional.negative_api.buffer` | 19 | 19 / 0 / 0 / 0 | 19 / 0 / 0 / 0 | 19 / 0 / 0 / 0 |
| `functional.negative_api.texture` | 134 | 125 / 0 / 9 / 0 | 125 / 0 / 9 / 0 | 125 / 0 / 9 / 0 |
| `functional.negative_api.fragment` | 15 | 15 / 0 / 0 / 0 | 15 / 0 / 0 / 0 | 15 / 0 / 0 / 0 |
| `functional.fbo.api` | 20 | 20 / 0 / 0 / 0 | 20 / 0 / 0 / 0 | 20 / 0 / 0 / 0 |
| `functional.fbo.completeness` | 372 | 303 / 0 / 69 / 0 | 303 / 0 / 69 / 0 | 303 / 0 / 69 / 0 |
| **Total** | 1,031 | 910 / 0 / 78 / 43 | 903 / 7 / 78 / 43 | 910 / 0 / 78 / 43 |

P is Pass, F Fail, NS NotSupported and C Crash. No case timed out or went
missing on any engine. `functional.state_query` by group, the same on all
three: boolean 48/48, floats 27/27, integers 249/252, string 5/5, texture
16/16, buffer_object 2/2, fbo 3/3, rbo 4/4, shader 10/39. The
`negative_api` and `fbo` rows are those groups' cases selected by name,
since the runner's families are one level up.

**NotSupported, with dEQP's reasons.** `negative_api.texture`'s nine are
`compressedtexsubimage2d_*`: "No suitable compressed formats found"
(`GL_NUM_COMPRESSED_TEXTURE_FORMATS` is 0). `fbo.completeness`'s 69 are
all `attachment_combinations`: upstream runs the 12 of 81 that core GLES
2.0 can express and refuses the rest, since more than one color
attachment needs `GL_NV_fbo_color_attachments` and a depth or stencil
texture needs `GL_OES_depth_texture` or `GL_OES_texture_stencil8`.

**Crashes: every one needed slice 4.** Each was the driver's loud abort in
a shader or program function (slice 3 plan, decision D3), identical on all
three engines; slice 4a implements all four (above):

| Function not implemented yet | `state_query` | `negative_api.state` |
|---|---:|---:|
| `glCreateShader` | 14 | 3 |
| `glGetShaderPrecisionFormat` | 12 | 1 |
| `glCreateProgram` | 6 | 5 |
| `glIsProgram` | 0 | 2 |

**WebKit `color_clear`: 7 failures, a confirmed JavaScriptCore defect.**
`masked_rgb`, `masked_rgba`, `masked_scissored_rgb`,
`masked_scissored_rgba`, `scissored_rgb`, `scissored_rgba` and
`short_scissored_rgb` fail their image comparison. Each result is one
color over the whole 512x512 buffer: the last clear's. A rerun at
`19949ed744` (2026-11-28) gave the same: WebKit 12 Pass and the same 7
Fail, Firefox and Chromium 19 Pass. The cases need history: in the
family's order `masked_rgb` fails only after the six cases before it, and
every later masked or scissored case in the chunk fails too.

The guest driver never sent those clears' scissor or color mask:

- **The stream lacks the state.** Decoded where the GPU worker receives
  it, WebKit's stream for `masked_rgb`'s first iteration holds each
  `ClearColor` and `Clear` but no `SetState`. Chromium's stream, from the
  same `deqp-gles2.wasm`, has a `SetState` with the color mask before each
  clear. So the GPU worker and WebGL never saw the masks.
- **The driver's memory shows the change.** The GPU worker read the
  driver's state out of the memory group, without changing guest code.
  After that iteration the context's `color_mask` is `[0,0,0,0]` on both
  engines. The copy last sent (`sent_clear_state.color_mask`) is
  `[1,1,1,1]` on WebKit and `[0,0,0,0]` on Chromium. At the 37 earlier
  readbacks the state was the same on both engines. So on WebKit
  `glClear`, which inlines `State::sync_clear_state`, answered "unchanged"
  for different values and skipped the update that follows.
- **It depends on the compiled code, not its inputs.** A driver build with
  a few counters added passed on WebKit. `glClear` was taken out of
  `deqp-gles2.wasm`, with stubs for the functions it calls, and called in
  a loop with a new mask each time. On Playwright WebKit 26.6 it stops
  updating the sent mask after about 36,000 calls. Chromium 153 and
  Firefox 155 answer correctly. In Playwright WebKit's own `jsc` shell it
  fails the same way, and answers correctly with the optimizing tier
  (OMG) disabled.

The cause is a JavaScriptCore code-generation defect, confirmed by a
standalone reproduction:
[`JSC-OMG-CCMP-DROPS-OR-OPERANDS`](../../tests/runtime-workarounds/JSC-OMG-CCMP-DROPS-OR-OPERANDS/entry.md).
On ARM64, OMG lowers a branch on "this OR of comparisons and plain values
is zero" to a chain of conditional compares that leaves some OR operands
out. `sync_clear_state`'s "nothing changed" branch has that shape. In
`glClear`'s OMG code the OR has seven operands, but the emitted compare
chain tests only two of them, so a changed color mask or scissor reads as
unchanged. A 71-byte hand-written module with the same shape returns the
wrong value on Playwright WebKit 26.6 and is correct on Chromium and
Firefox. The released JavaScriptCore of macOS 27.2.1 compiles it
correctly. The fork instrumentation's `try_table`/`loop` wrapper is not
part of the defect: the reduced module has no exception handling or loop.
Removing the wrapper only changed whether `glClear` produced the shape.

There is no workaround in the tree; the entry lists the possible
platform-level mitigations and their costs. An earlier note that a 1x1
read after each clear hid the defect is withdrawn: that run had only
`short_scissored_rgb`, which passes alone anyway. Evidence is in
`.context/d-wk1/` of the producing worktree: the decoded streams, the
state dumps, the extracted function with its harness, and the reduction
(`reduce/`).

**`GL_OES_rgb8_rgba8` (Ruling S16)** changes dEQP's expectations, not
these counts. Firefox at `d4bedd42e6` gave the same 303 Pass and 69
NotSupported in `fbo.completeness` as before the extension. With the
extension, `renderable.renderbuffer.color0.rgba8` expects "one of
GL_FRAMEBUFFER_UNSUPPORTED or GL_FRAMEBUFFER_COMPLETE" and receives
`COMPLETE`. Without it, the case expected `GL_INVALID_ENUM` from
`glRenderbufferStorage`, and received it. RGBA and RGB byte textures are
now complete attachments where they were `INCOMPLETE_ATTACHMENT`. The 69
NotSupported cases need other extensions, so the count does not change.

**Copies between component sizes (Ruling S17)** are not in these
families; dEQP copies textures only in its shader-based texture families.
`programs/kgpu-egl-fbo.c` covers them in `kgpu-egl-clear.spec.ts`, and
passes on all three engines. It passed on all three *before* the executor
converted these copies too: the engines accept the single copy that ES
3.0.6 §3.8.5 refuses ([architecture](../architecture.md), textures).

**WebKit completed the whole selection.** Each crash restarts its chunk in
a fresh kernel, which on JavaScriptCore provisions the memory group's
whole 1 GiB backing again
([`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`](../../tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/entry.md)).
The 43 crash attempts all fit; `maximumPages` stays 16384. The runner's
`page.route` delivery of the GPU executor module works on WebKit.

Evidence for these runs is kept in `.context/s3t7-kgpu-cts/` of the
producing worktree: the selectors, `runs.sh`, and each run's
`summary.json` and `cases.tsv`.

### Results with framebuffers

Run 2026-11-28 at commit `66a9773d00`, on Firefox 155.0 only, with the
same settings. Superseded above, with the same counts on Firefox:
`functional.fbo.api` 20/20, `functional.fbo.completeness` 303 Pass and 69
NotSupported, `functional.state_query.fbo` 3/3 and `.rbo` 4/4,
`functional.negative_api.buffer` 19/19, `functional.state_query` 364 Pass
and 32 Crash, and `functional.negative_api.state` 20 Pass and 11 Crash.
`negative_api.buffer.read_pixels`, which failed at `ce8edac302`, passed
from then on (Ruling S14). Evidence is in `.context/s3t6-kgpu-cts/`.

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

- **WebKit `color_clear`.** Seven cases fail on WebKit only. The guest
  driver's `glClear` runs wrongly there after a long history: a confirmed
  JavaScriptCore defect
  ([`JSC-OMG-CCMP-DROPS-OR-OPERANDS`](../../tests/runtime-workarounds/JSC-OMG-CCMP-DROPS-OR-OPERANDS/entry.md)),
  with no workaround (above).
- **Stream retention is bounded by polling, not capped.** The driver keeps
  each submitted stream and upload staging copy until it retires. A flush
  holding eight streams, or more than 16 MiB of staging, polls the oldest;
  a context that is kept but never flushed again holds up to seven
  (`RECLAIM_AT - 1`) until a wait, a flush or its destroy. A context
  destroyed with unretired work is not leaked: it waits on the driver's
  retiring list until its work retires, then is freed and destroyed
  (ruling S13, [architecture](../architecture.md), command buffers).
- **Two costs are unmeasured.** Past eight held streams each flush makes
  one zero-timeout `kgpu wait`. The GPU worker reads WebGL's `getError`
  after each texture image, copy, blit, parameter, buffer fill, storage,
  attachment and framebuffer-object clear, and each is a synchronous round
  trip to the renderer. Neither has been benchmarked, so no performance
  claim is made.
- **`./run.sh test browser-memory` is waived** for slice 3 (Ruling R20):
  no shipped image opens the kgpu device yet. Slice 3 added GPU-worker
  objects with their own lifetimes, so it is due when slice 6 moves the
  demos.
- **Draw-time boundaries (slice 4b Task 5).** `glDrawArrays` and
  `glDrawElements` are implemented, but WebGL 2 has no draw for three GLES
  2.0 states, each refused with `GL_INVALID_OPERATION` and one
  `kandelo-gl:` diagnostic per context:
  - a constant-color blend factor (`CONSTANT_COLOR`,
    `ONE_MINUS_CONSTANT_COLOR`) against a constant-alpha one in the RGB
    pair, when the blend color's RGB is not its alpha (F5; WebGL 1.0
    §6.13). With the RGB equal to the alpha, or blending off, the executor
    lowers the factors and the draw is made;
  - front and back stencil references, value masks or writemasks that
    differ in the stencil buffer's bits, with the stencil test on, in a
    draw of polygons with culling off (WebGL 1.0 §6.10). Points and lines
    use the front state only (§4.1.4), and with culling on only one face
    reaches the test (§3.5.1), so those draws are made with that face's
    reference and masks;
  - a depth range with near past far, with the depth test on, or with a
    program that statically uses `gl_FragCoord` (whose z is the window
    depth) or `gl_DepthRange` (WebGL 1.0 §6.12). Only where nothing
    observes the range (the test off and neither built-in used) is it
    sent ordered and the draw made. Any static use of `gl_FragCoord`
    counts, since the front end does not track which components are read.
- **Each draw reads `getError`.** The WebGL 2 backend checks every draw for
  a refusal, a synchronous round trip to the renderer. Its cost is not
  measured.
- **dEQP's rendering families have not run** on the draws yet (slice 4b
  Task 6).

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
