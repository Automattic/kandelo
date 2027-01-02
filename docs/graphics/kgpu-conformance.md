# kgpu dEQP conformance record

What upstream dEQP-GLES3, dEQP-GLES2 and dEQP-EGL report for the Rust GL driver
(`crates/kandelo-gl`) on the kgpu stack. The executables are the
[`graphics-cts`](../../packages/registry/graphics-cts/README.md) package:
the pinned VK-GL-CTS revision `a119e62de3bb38dae67f05abee8acd011e0c729c`,
linked to the driver, run in a trusted memory group with the kgpu GPU
worker. Since the Rust GPU switch the driver is the SDK sysroot's
`libEGL.a` and `libGLESv2.a`; before it, the package linked
`libkandelo_gl.a` (from Rust GPU slice 6 through a library package), and
the package had a kgpu-specific name beside the old stack's dEQP builds,
which the switch deleted. The records below use the current package name.
Since Rust GPU slice 6 Task 6 (ruling H8) the runner takes the package's
own grouped outputs: the guest image holds each ordinary executable at
`/bin` and its `shared_memory_from` output where the shell composer
installs one, and the runner launches the ordinary path with a
`memoryGroup` launch attribute into a group that has the GPU, on a kgpu
display machine. A launch
whose process is not a group participant fails the run. Both suites run
on the GBM display of that machine: EGL since slice 5 Task 11, GLES2 in
hidden GBM windows since slice 6 (before, on the surfaceless/pbuffer
display). The case inventory and its accounting are described in
[conformance consumers](conformance-testing.md). Only results listed here
were run; nothing is inferred for an engine or family that is not listed.

These records are results, not a conformance claim. Every engine fails
cases each suite requires, at WebGL 2's boundaries, so the driver's EGL
configs claim conformance for no API (`EGL_CONFORMANT` 0; see
[architecture](../architecture.md), OpenGL ES 3.0).

Each run is one command per family and engine:

```sh
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh gles2 <engine> <family>
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh egl <engine> <family>
```

Runs recorded before the switch also passed the runner's stack option,
which selected this stack; the switch removed the option.

For GLES2 the runner passes upstream's `--deqp-egl-display-type=gbm
--deqp-egl-window-type=gbm --deqp-visibility=hidden
--deqp-surface-type=window --deqp-gl-config-name=rgba8888d24s8ms0
--deqp-surface-width=512 --deqp-surface-height=512`: a hidden 512x512 GBM
window of the GBM display's RGBA8888, depth 24, stencil 8 config, which
the driver renders y-flipped into kgpu BOs (slice 5 ruling G9). The size
is that of the earlier pbuffers. `KANDELO_CTS_KGPU_SURFACE=pbuffer` keeps
the slice 5 arguments, `--deqp-surface-type=pbuffer
--deqp-gl-config-name=rgba8888d24s8ms0` (a 512x512 RGBA8888 pbuffer with
depth 24 and stencil 8 on the surfaceless display), for comparison runs.
Results recorded before slice 6 Task 6 are pbuffer results. For EGL it
passes `--deqp-egl-display-type=gbm --deqp-egl-window-type=gbm
--deqp-visibility=hidden`. The machine is a kgpu display machine, so a GBM
surface's frames are kgpu BOs. A crash is attributed to the open case and the
chunk resumes after it in a fresh kernel, up to `KANDELO_CTS_MAX_ATTEMPTS`
attempts (default 8).

Since slice 6 Task 6, a chunk record's `artifacts.program` is the digest of
the ordinary program the runner writes at `/bin`, and `groupedProgram` and
`groupedArchive` name the packaged grouped output and its archive. In slice
5 kgpu records, `artifacts.program` was the digest of the grouped module the
harness converted, with `ordinaryProgram` beside it. Compare records across
the two by these fields' meanings, not their names.

## Current results

### OpenGL ES 3.0: the conformance groups on three engines

Run 2026-12-09 and 2026-12-10 on Playwright headless Chromium
159.0.8154.6, Firefox 159.0 and WebKit 27.2 (macOS, Apple silicon), one
engine at a time, at `c5e0827e98`. dEQP-GLES3 ran on the same hidden
512x512 GBM windows as GLES2 (above), with an ES 3.0 context. The
selection is every case of each suite's conformance groups: dEQP-GLES3
`accuracy`, `functional` and `info` (45,738 cases), dEQP-GLES2
`accuracy`, `capability`, `functional` and `info` (17,775), and dEQP-EGL
`functional` and `info` (3,925). The `performance` and `stress` groups,
which measure speed and exhaustion rather than conformance, were not run.
Evidence: `.context/es3/results/{gles3,gles2,egl}-conf-c5e0827e98/`.

**dEQP-GLES3**, Pass / Fail / Crash / NotSupported / InternalError:

| Engine | Pass | Fail | Crash | NotSupported | InternalError | Other |
|---|---|---|---|---|---|---|
| Chromium | 41,825 | 37 | 4 | 2,590 | 1,278 | 4 QW |
| WebKit | 41,820 | 37 | 4 | 2,590 | 1,278 | 4 QW, 5 CW |
| Firefox | 41,768 | 90 | 4 | 2,590 | 1,278 | 4 QW, 3 CW, 1 Timeout |

The InternalErrors are all `shaders.builtin_functions` precision cases,
"Reference oracle requires an unavailable rounding mode": dEQP's
reference needs directed rounding (`FE_UPWARD` and the others), which
WebAssembly does not have ([Wasm limitations](../wasm-limitations.md)).
That is a Kandelo boundary, not a driver result. The NotSupported cases
are features the driver does not expose: more than 4 samples, RGB16F
rendering, separate depth and stencil images, ASTC and the ES 3.1+
extensions.

Every Fail and Crash on Chromium and WebKit but one was fixed at
`57d496ced0`, and the regate below shows them passing: the level-of-detail
bias limit (10), constant-expression derivatives (12), `lowp uint`
negation (8), MIN and MAX blending with a folded constant factor (6
`fragment_ops`), `DEPTH32F_STENCIL8` cube faces specified one at a time
(2 crashes) and the two `pbo.upload.split_upload_last_*` crashes (which of the
fixes cured them was not isolated). The one left is `fbo.completeness.size.distinct`: ES 3.0 makes
a framebuffer of different-sized attachments complete, and WebGL 2
refuses it (Known gaps).

**dEQP-GLES2**: Chromium 17,383 Pass / 35 Fail, WebKit 17,382 / 35,
Firefox 17,363 / 56; 353 NotSupported each. Against the last
full run before ES 3.0 (29, 29 and 50 Fails), the 6 more on every engine are
`texture.mipmap.{2d,cube}.bias`, broken by an interim level-of-detail
bias clamp and passing again at `57d496ced0`. The rest are the known
seamless cube filtering boundary and the sized `R8`/`RG8` disagreement.

**dEQP-EGL**, the same case for case on all three engines: Pass 610,
Fail 132, NotSupported 2,888, Missing 294, QualityWarning 1. Every Fail
and Missing case is the "No sharing" gap: `sharing` (98 Fail; dEQP's
sharing threads abort the process when the share context is refused,
which leaves the 294 Missing), and the cases that make a second context
current on one pbuffer (`color_clears`, `render`, `query_context`,
`multicontext`, `thread_cleanup`). Their number grew from 9 before ES
3.0 because ES 3.0 configs now exist: the `gles3` and `gles2_gles3` variants,
and `query_context`'s second API, meet the same limit.

**Regate at `57d496ced0`** (adds multisampled window configs), the
families those changes touch: dEQP-GLES3 `fbo`, `texture.mipmap`,
`texture.format`, `texture.specification`, `pbo`, `negative_api.texture`,
`shaders.constant_expressions`, `shaders.operator.unary_operator`,
`shaders.invariance`, `fragment_ops`, `multisample`, `state_query` and
`implementation_limits` (10,071 cases); dEQP-GLES2 `texture.mipmap`,
`fragment_ops`, `fbo`, `state_query`, `shaders.invariance` and
`implementation_limits` (3,194); dEQP-EGL `choose_config`,
`query_config`, `create_context`, `query_context`, `create_surface`,
`query_surface`, `swap_buffers`, `preserve_swap`, `resize`,
`color_clears`, `render`, `multicontext` and `info` (1,045). Evidence:
`.context/es3/results/regate-57d496ced0/`.

| Engine | GLES3 Pass / Fail | GLES2 Pass / Fail | EGL Pass / Fail |
|---|---|---|---|
| Chromium | 9,946 / 1 | 3,021 / 12 | 211 / 33 |
| WebKit | 9,946 / 1 | 3,021 / 12 | 211 / 33 |
| Firefox | 9,897 / 50 | 3,000 / 33 | 211 / 33 |

Chromium and WebKit fail only the boundaries named above. The EGL Fails
are all "No sharing"; `choose_config` and `query_config` pass with the
multisampled configs. Firefox fails, besides those, cases Chromium and
WebKit pass with the same driver output. Standalone WebGL 2 pages with no
Kandelo code reproduce these as confirmed Firefox defects, on Firefox
159.0 and not on Chromium or WebKit:

- `shaders.invariance` (12 in each suite):
  [`FIREFOX-INVARIANT-POSITION-IGNORED`](../../tests/runtime-workarounds/FIREFOX-INVARIANT-POSITION-IGNORED/entry.md).
  GLES2 meets it too because the driver emits every shader as GLSL ES
  3.00.
- `texture.mipmap.*.projected` (19 in GLES3, 9 in GLES2; the other 2
  GLES2 cases are the seamless cube boundary on every engine): the level
  of detail falls below the ES 3.0.6 §3.8.10.1 lower bound along the
  triangles' shared edge,
  [`FIREFOX-PROJECTED-MIPMAP-EDGE-LOD`](../../tests/runtime-workarounds/FIREFOX-PROJECTED-MIPMAP-EDGE-LOD/entry.md).
- `multisample.fbo_{4,max}_samples` coverage-invert cases (4):
  `SAMPLE_COVERAGE_INVERT` is ignored (§4.1.3),
  [`FIREFOX-SAMPLE-COVERAGE-INVERT-IGNORED`](../../tests/runtime-workarounds/FIREFOX-SAMPLE-COVERAGE-INVERT-IGNORED/entry.md).
- `fbo.blit.rect.nearest_consistency_{min, min_reverse_src_dst_x,
  min_reverse_src_dst_y}` (3): a minifying `NEAREST` blit is not
  separable (§4.3.3),
  [`FIREFOX-BLIT-NEAREST-MIN-INCONSISTENT`](../../tests/runtime-workarounds/FIREFOX-BLIT-NEAREST-MIN-INCONSISTENT/entry.md).

The other 11 Firefox blit Fails remain suspected Firefox defects: the
magnifying `nearest_consistency_mag*` cases (3), whose standalone
variants are consistent, the `out_of_bounds*_linear` cases (7) and
`fbo.blit.default_framebuffer.srgb8_alpha8_linear_out_of_bounds_blit_to_default`
(1). The full run also had 4 `shaders.texture_functions.texturegrad`
Fails on Firefox, which the regate did not select. They are a confirmed
Firefox defect, not intermittent: cube `textureGrad` drops one tangential
gradient component per face,
[`FIREFOX-CUBE-GRAD-COMPONENT-DROPPED`](../../tests/runtime-workarounds/FIREFOX-CUBE-GRAD-COMPONENT-DROPPED/entry.md).
A `texture.units.all_units.only_2d` Timeout on Firefox was not rerun.

**Regate at `19b203f10c`** (the level-of-detail bias limit becomes 14
and a renderer requirement; `EGL_CONFORMANT` becomes 0): dEQP-GLES3 and
dEQP-GLES2 `info`, `color_clear`, `texture.mipmap`,
`shaders.texture_functions`, `state_query` and `implementation_limits`
(1,875 and 569 cases), and dEQP-EGL `choose_config`, `query_config`,
`create_context`, `query_context` and `info` (191), on all three
engines. Every case has the status it had in the last run that selected
it (the regate above, else the full run). The suites still choose their
configs with no conformance bit set. Evidence:
`.context/es3/results/regate-19b203f10c/`.

| Engine | GLES3 Pass / Fail | GLES2 Pass / Fail | EGL Pass / Fail |
|---|---|---|---|
| Chromium | 1,866 / 0 | 562 / 7 | 114 / 8 |
| WebKit | 1,866 / 0 | 562 / 7 | 114 / 8 |
| Firefox | 1,843 / 23 | 553 / 16 | 114 / 8 |

The GLES2 Fails on every engine are the seamless cube boundary, the EGL
Fails "No sharing" (`query_context` on a second pbuffer context), and
Firefox's others its projected-mipmap and cube `textureGrad` defects
above.

### Slice 7 Task 7: `GL_OES_texture_npot`, Firefox

Run 2026-12-03 on Playwright headless Firefox 155.0, after
the driver added `GL_OES_texture_npot` for LÖVE (tree `d1fc3ded2b`, with
`graphics-cts` rebootstrapped on it). Same selection as Task 1 below:
dEQP-GLES2 `functional.texture`, `functional.fbo`, `capability.extensions`
and `functional.read_pixels` (1,773 cases). Pass 1,436, Fail 37,
NotSupported 299, QualityWarning 1. Against Task 1's run, case by case,
the only movement is `capability.extensions.uncompressed_texture_formats.
GL_OES_texture_npot`, NotSupported to Pass; no case left Pass. Evidence:
`.context/s7t6b/cts/gles2-firefox-sel/`. WebKit, Chromium and the other
families were not rerun.

### Slice 7 Task 1: wlroots' extensions, Firefox

Run 2026-12-02 on Playwright headless Firefox 155.0, after
slice 7 Task 1 added `EGL_EXT_platform_base`,
`GL_EXT_texture_format_BGRA8888`, `GL_EXT_unpack_subimage`,
`GL_EXT_read_format_bgra`, `GL_KHR_robustness` and
`GL_OES_EGL_image_external` to the driver (tree `00ab127326` plus the
harness change below). Only these families were run; the other families
and engines keep their slice 6 Task 9 results. Evidence:
`.context/s7t1b/cts/` and the comparisons `.context/s7t1b/cmp-*.txt`,
case by case against `.context/s6t9/cts/`.

- **dEQP-GLES2 `functional.texture`, `functional.fbo`,
  `capability.extensions`, `functional.read_pixels`** (1,773 cases): Pass
  1,435, Fail 37, NotSupported 300, QualityWarning 1, against slice 6's
  1,368 / 37 / 367 / 1. The only movement is 67 NotSupported to Pass: the
  three new `capability.extensions` rows (`GL_EXT_read_format_bgra`,
  `GL_EXT_unpack_subimage`, `GL_EXT_texture_format_BGRA8888`) and 64
  `functional.fbo.render.*_bgra*` cases, which dEQP runs only with
  `GL_EXT_texture_format_BGRA8888`. No case went from Pass to anything
  else, and the 37 Fails are the same cases with the same reasons.
- **dEQP-EGL `create_surface`, `get_proc_address`, `client_extensions`**
  (359 cases): Pass 235, NotSupported 123, QualityWarning 1, against 229 /
  129 / 1. The six `create_surface.platform_ext_window.*` cases now pass:
  the `graphics-cts` harness claims the GBM window's
  `eglCreatePlatformWindowSurfaceEXT` and the display's
  `eglGetPlatformDisplayEXT` (revision 5). Before that change they stayed
  NotSupported ("Native window doesn't support
  eglCreatePlatformWindowSurfaceEXT()"), as the harness, not the driver,
  declared.

### Slice 6 Task 9: the whole round on windows, three engines

Run 2026-12-02 at `02c328e030` on Playwright headless Firefox 155.0, WebKit
26.6 and Chromium 153.0.8010.12, one run at a time, in the slice 5 Task 11
order: dEQP-GLES2 Firefox, WebKit, Chromium; the F13 set; `flush_finish`;
dEQP-EGL main families; `robustness.reset_context` last, each engine in a
fresh browser. Every dEQP process was the packaged grouped program, a
memory-group participant, on a kgpu display machine, and GLES2 rendered
into hidden 512x512 GBM windows (above). The baseline is the slice 5 Task
11 pbuffer run (and Task 12's `image` rerun for EGL). Only the wording of
the driver's `EOPNOTSUPP` diagnostic changed after this build
(`d778e40c50`), and no dEQP process, always a group member, reaches it.
Evidence:
`.context/s6t9/cts/` (one directory per run with `summary.json` and
`cases.tsv`; `runs.tsv`), comparisons `.context/s6t9/cmp-*.txt`.

**dEQP-GLES2, slice 5's selection (18,155 cases per engine)**, Pass / Fail
/ NotSupported / Crash:

| Engine | Slice 6 Task 9 (windows) | Slice 5 (pbuffers) |
|---|---|---|
| Firefox | 17,601 / 50 / 501 / 0 (3 QW) | 17,560 / 42 / 548 / 0 (3 CW, 2 QW) |
| WebKit | 17,621 / 29 / 501 / 0 (1 CW, 3 QW) | 17,578 / 23 / 548 / 0 (3 CW, 2 QW, 1 Timeout) |
| Chromium | 17,621 / 29 / 501 / 0 (1 CW, 3 QW) | 17,579 / 23 / 548 / 0 (3 CW, 2 QW) |

Every status that changed from slice 5:
- **47 NotSupported to Pass on every engine:** cases slice 6 Tasks 2 and
  4 enabled: 41 half-float `texture.specification` cases, 2
  `stress.special_float.framebuffer`, and the extension checks for
  `GL_EXT_color_buffer_half_float`, `GL_OES_texture_half_float(_linear)`
  and `GL_EXT_texture_rg`.
- **6 Pass to Fail on every engine:**
  `fbo.completeness.renderable.texture.{color0,depth,stencil}.{r8,rg8}`,
  "Expected no error but got GL_INVALID_VALUE". These are the sized
  `R8`/`RG8` `glTexImage2D` disagreement ruled at Task 4: the driver
  follows `EXT_texture_rg`, which takes only unsized `RED_EXT`/`RG_EXT`
  internal formats, and dEQP passes the sized ones. In slice 5, before
  the driver listed the extension, they passed. Slice 7 Task 10 read
  dEQP's table to see whether it gates them on
  `GL_OES_required_internalformat`; it does not (below).
- **1 Pass to QualityWarning on every engine:**
  `fbo.completeness.renderable.texture.color0.rgb_half_float_oes`, "could
  have checked as complete but did not". The driver makes an RGB
  half-float color attachment incomplete (WebGL 2 cannot render to
  RGB16F; half-float review I2), which the spec allows.
- **2 Pass to Fail on Firefox only:**
  `texture.mipmap.2d.projected.linear_linear_repeat` and
  `texture.mipmap.cube.projected.nearest_nearest` (4 and 5 invalid
  pixels). They join the suspected Firefox projected-mipmap family
  (Known gaps; 9 cases in slice 5, 11 here); WebKit and Chromium pass
  all of them. These cases had not run on windows before; whether the
  surface or the engine moved them was not separated.
- **CompatibilityWarning to Pass:** `flush_finish` 3 on Firefox, 2 on
  WebKit and Chromium; one warning remains on each of WebKit
  (`finish`) and Chromium (`finish_wait`) in the full run. WebKit's
  `performance.api` Timeout of slice 5 passes.

**F13 set:** Chromium `performance.blend#000` then `performance.texture#000`
in one browser, 38 Pass; WebKit `performance.texture#000` then
`stress.draw` in one browser, 47 Pass. No context was lost. The five
`performance` `#000` chunks passed 113/113 on each engine.

**`functional.flush_finish` alone:** Firefox 5 Pass; WebKit 4 Pass and 1
CompatibilityWarning (`flush`); Chromium 3 Pass and 2 CompatibilityWarning
(`finish_wait`, `flush`), "Suspicious performance behavior". These are
timing heuristics; the machine carried other worktrees' builds (load
average 40 to 65 that day).

**dEQP-EGL**, the slice 5 families without `reset_context`, 1,609 cases:
Pass 554, Fail 10, NotSupported 1,044, QualityWarning 1 on each engine,
the same case for case on all three. Against slice 5 only
`image.api.create_image_gles2_tex2d_{red,rg}` changed (NotSupported to
Pass, Task 8). The 10 Fails are slice 5's boundaries.

**`functional.robustness.reset_context`**, last and alone per engine: 52
NotSupported on each, as in slice 5 (the robustness cases need an ES 3
config).

### Slice 6 Task 8: red, red-green and half-float EGLImages (Firefox only)

The driver now makes EGLImages of red, red-green and half-float GL objects
(stream version 23; `docs/architecture.md`, "Red, red-green and half-float
EGLImages"). dEQP-EGL ran on Firefox 155 with the slice 5 families (all but
`robustness.reset_context`) at `f8fe524f8f`: Pass 554, Fail 10,
NotSupported 1,044, QualityWarning 1. Against the Task 6 run below, exactly
two cases changed, `image.api.create_image_gles2_tex2d_red` and `_rg`, Fail
to Pass. Those are the slice 5 Task 12 totals plus the two cases, which were
NotSupported before Task 4 listed `GL_EXT_texture_rg`. Every one of the
1,609 cases otherwise has its Task 6 status. Evidence:
`.context/s6t8/ff-egl-main` (`summary.json`, `cases.tsv`).

A mutant run with the runner's `executionBackend` removed
(`functional.query_context` on Firefox) failed both chunks with
`CtsInfrastructureError: kgpu CTS: the launched dEQP process is not a
memory-group participant` and counted their 65 cases Missing, so the
runner's own wiring, not only its predicate, refuses an ungrouped launch
(Tasks 6-7 review m7). Evidence: `.context/s6t8/m7-mutant.log`.

### Slice 6 Task 6: the packaged grouped executables, GLES2 on windows (Firefox only)

The runner now launches the package's grouped outputs and runs GLES2 in
hidden GBM windows (see above). Firefox 155 ran a window subset at
`bfef1f8245` plus the Task 6 changes, with 25-case chunks: `info`,
`functional.color_clear`, `fbo.render`, `shaders.builtin_variable`,
`flush_finish`, `read_pixels`, `rasterization`, `polygon_offset`,
`depth_stencil_clear`, `depth_range`, `clip_control`,
`fragment_ops.{scissor,depth,stencil,interaction,random}`, `multisample`,
`dither`, `clipping`, `texture.specification`, `shaders.fragdata`,
`shaders.discard`, `implementation_limits` and `draw`, 1,713 cases. The
rendering families among them draw into or read the default framebuffer,
so they go through the window's y-flip; `implementation_limits` and most
of `info` are `glGet` queries, which do not. The baseline is the slice 5 Task 11 Firefox
pbuffer run, with the `texture` and `fbo` families taken from the Task 4
run above.

| Families | Pbuffer baseline P / F / NS | Windows P / F / NS |
|---|---|---|
| The 1,713 cases above | 1,512 / 0 / 196 (3 CW, 2 QW) | 1,515 / 0 / 196 (2 QW) |

- The 3 changed statuses are `flush_finish.{finish,finish_wait,flush}`,
  CompatibilityWarning in slice 5 and Pass here. These are timing
  heuristics: they passed at slice 6 Task 1 on pbuffers as well, under
  lower load.
- Every other case has its baseline status, so no window result differs
  from a pbuffer one. `info.render_target` reports a 512x512 RGBA8 render
  target with depth 24 and stencil 8. dEQP compares what it reads back,
  so this shows the flip is undone consistently for reads (`glReadPixels`,
  `glCopyTex*`, `gl_FragCoord`, front faces, scissor and viewport); the
  orientation of a scanned-out frame is pinned by
  `apps/browser-demos/test/kgpu-egl-gbm.spec.ts`, not by dEQP.
- Each of the 84 chunks ran in one attempt, and each attempt's launched
  process was a memory-group participant.

dEQP-EGL ran on Firefox with the slice 5 families (all but
`robustness.reset_context`): Pass 552, Fail 12, NotSupported 1,044,
QualityWarning 1. Against the slice 5 Task 12 Firefox run, two cases
changed. `image.api.create_image_gles2_tex2d_red` and `_rg` went from
NotSupported to Fail ("Got EGL_BAD_MATCH: eglCreateImageKHR()"). Since
Task 4 the driver lists `GL_EXT_texture_rg`, so dEQP now runs them, but
the driver then refused an EGLImage of a red or red-green texture (a
Known gap Task 8 closed; both pass there). This is not a runner or
surface change. Every
`create_surface` and `image` case is otherwise unchanged.

A `KANDELO_CTS_KGPU_SURFACE=pbuffer` run of `functional.color_clear` passed
19 of 19 with the slice 5 arguments.

Evidence: `.context/s6t6/` (`ff-gles2-window`, `ff-egl-main`,
`ff-egl-image-create-surface`, `ff-color-clear-{window,pbuffer}`; each
with `summary.json` and `cases.tsv`).

### Slice 6: half-float textures and color buffers (Firefox only)

Rust GPU slice 6 adds `GL_OES_texture_half_float`,
`GL_OES_texture_half_float_linear` and `GL_EXT_color_buffer_half_float`
(stream version 21; `docs/architecture.md`, "Half floats"). dEQP-GLES2
`functional.texture`, `functional.fbo` and `capability.extensions` ran on
Firefox 155 at `db9d6013e2` (25-case chunks, 1,765 cases), against the
slice 4b Task 7 Firefox results for the same cases:

| Families | Slice 4b P / F / NS / C | Slice 6 P / F / NS / C |
|---|---|---|
| `functional.texture`, `functional.fbo`, `capability.extensions` | 1,323 / 29 / 413 / 0 | 1,362 / 35 / 368 / 0 |

- 45 cases that were NotSupported now pass: every half-float case of
  `texture.specification` (`basic_teximage2d`, `basic_texsubimage2d` and
  `texsubimage2d_empty_tex` for `rgba16f`, `rgb16f`, `la16f`, `l16f` and
  `a16f`, 2D and cube, and 11 `random_teximage2d` cases) and four
  `capability.extensions` cases, the three new extensions and
  `GL_EXT_robustness`.
- 6 cases that passed now fail:
  `fbo.completeness.renderable.renderbuffer.{color0,depth,stencil}.{r16f,rg16f}`.
  dEQP's shared format table makes `R16F` and `RG16F` valid renderbuffer
  formats with `GL_EXT_color_buffer_half_float` alone; the extension says
  to ignore them unless `GL_EXT_texture_rg` is supported, which the driver
  does not expose, so `glRenderbufferStorage` answers `GL_INVALID_ENUM`.
- Every other case has the slice 4b result. A first run at `0594be2526`
  lost the context on RGB, luminance and alpha half-float images (WebGL 2
  takes half floats only sized), which `db9d6013e2` fixed.

Evidence: `.context/s6t2/` (summary and both runs' `cases.tsv`).

### Slice 6 Task 4: `GL_EXT_texture_rg` (Firefox only)

The driver then advertised `GL_EXT_texture_rg` (stream version 22;
`docs/architecture.md`, "Red and red-green images"), with the half-float
review fixes (fragment colors and the blend color unclamped on
floating-point targets, RGB half-float textures incomplete attachments).
The same families ran on Firefox at `1fdbdeee02`: 1,362 / 35 / 367 / 0,
and 1 QualityWarning, against the run above.

- 7 cases now pass: the six
  `fbo.completeness.renderable.renderbuffer.{color0,depth,stencil}.{r16f,rg16f}`
  cases, and `capability.extensions.uncompressed_texture_formats.GL_EXT_texture_rg`.
- `fbo.completeness.renderable.texture.color0.rgb_half_float_oes` is a
  QualityWarning: the attachment is now incomplete, as the extension says
  (only RGBA half-float textures are renderable), which dEQP accepts with
  a warning.
- 6 cases that passed now fail:
  `fbo.completeness.renderable.texture.{color0,depth,stencil}.{r8,rg8}`.
  dEQP's table marks the sized `GL_R8` and `GL_RG8` as valid texture
  formats with `GL_EXT_texture_rg`. The extension accepts only `RED_EXT`
  and `RG_EXT` as `glTexImage2D`'s internal format (`R8_EXT` and `RG8_EXT`
  are renderbuffer formats), so the driver answers `GL_INVALID_VALUE`, as
  GLES 2.0 §3.7.1 says for any other internal format. The unsized RED and
  RG textures dEQP also lists pass.

  Slice 7 Task 10 checked which extension dEQP gates these rows on. The
  ES2 completeness test adds the shared table `s_esExtFormats`
  (`es2fFboCompletenessTests.cpp:350-353`). Its `GL_R8` and `GL_RG8`
  entries (`s_extTextureRgRboFormats`, `glsFboCompletenessTests.cpp:120-123`)
  are `REQUIRED_RENDERABLE | COLOR_RENDERABLE | RENDERBUFFER_VALID |
  TEXTURE_VALID` under `"GL_EXT_texture_rg"` alone (`:236-237`). A row
  applies only if every extension it names is supported
  (`glsFboUtil.cpp:233-269`), and the test creates the texture with
  `glTexImage2D(target, level, internalFormat, …)`
  (`glsFboUtil.cpp:337-345`), so the sized enum reaches `internalformat`.
  `GL_OES_required_internalformat` appears in the table only for other
  formats (RGB5_A1, RGBA8, RGBA4, RGB565, DEPTH_COMPONENT16, RGB8, packed
  depth-stencil, 24- and 32-bit depth, 10-bit), never with R8 or RG8. The
  ES2 file's own sized R8/RG8 row requires `DEQP_gles3_core_compatible`
  (`es2fFboCompletenessTests.cpp:110-112, 168-170`), which an ES 2.0
  context is not.

  Side by side, `EXT_texture_rg` adds `RED_EXT` and `RG_EXT` as texture
  formats (unsized internal formats for `TexImage2D`) and `R8_EXT` and
  `RG8_EXT` only as `RenderbufferStorage` formats. dEQP's
  `TEXTURE_VALID` on the sized pair is therefore wider than the
  extension it names. The driver keeps following the extension, and the
  six cases stay a recorded disagreement. Exposing
  `GL_OES_required_internalformat`, which would make sized internal
  formats legal in `glTexImage2D`, would change this; it is not exposed
  in iteration 1, because no target program uses it.

Evidence: `.context/s6t4/cts-ff/` (summary and `cases.tsv`).

### Slice 5 Task 11: dEQP-EGL, and dEQP-GLES2 after the slice

Run 2026-11-30 on Playwright headless Firefox 155.0, WebKit 26.6 and
Chromium 153.0.8010.12, in that order, one engine at a time.

**dEQP-EGL, GBM display.** Families run: `info`,
`functional.client_extensions`, `get_proc_address`, `choose_config`,
`query_config`, `create_context`, `query_context`, `create_surface`,
`query_surface`, `surfaceless_context`, `swap_buffers`, `preserve_swap`,
`resize`, `color_clears`, `render`, `fence_sync`, `reusable_sync`,
`image`, `robustness.create_context`, `robustness.negative_context`,
`negative_api`, `multithread` and `thread_cleanup`. Task 11 ran them at
`e4cbb1e7bc`, with `functional.fence_sync` rerun at that build. Task 12
then reran `image` on all three engines, and every family but
`reset_context` on Firefox, at `a0715638ef`. The table takes the `image`
row from Task 12 and the rest from Task 11, and the statuses match case
for case on all three engines. P is Pass, F Fail and NS NotSupported.

The 10 Fails are all boundaries:
- 9 hit the pbuffer first-context limit (Known gaps, "No sharing"):
  `color_clears` and `render` `multi_context`/`multi_thread` `*_pbuffer`
  (4 + 4), and `thread_cleanup.multi_context_single_surface`. Each fails
  with `EGL_BAD_MATCH` at `eglMakeCurrent` or at the image comparison
  after it. Their window variants pass, or are NotSupported for want of
  a config.
- `create_context.no_config` needs a no-config ES 3 context, and the
  driver is ES 2.0 only.

The QualityWarning is `get_proc_address.core.gles`: GLES 1 names resolve,
because they are the ES 2.0 functions of the same name.

| Family | Cases | Firefox P / F / NS | WebKit P / F / NS | Chromium P / F / NS |
|---|---:|---|---|---|
| `choose_config` | 67 | 62 / 0 / 5 | 62 / 0 / 5 | 62 / 0 / 5 |
| `client_extensions` | 3 | 3 / 0 / 0 | 3 / 0 / 0 | 3 / 0 / 0 |
| `color_clears` | 384 | 8 / 4 / 372 | 8 / 4 / 372 | 8 / 4 / 372 |
| `create_context` | 22 | 6 / 1 / 15 | 6 / 1 / 15 | 6 / 1 / 15 |
| `create_surface` | 147 | 18 / 0 / 129 | 18 / 0 / 129 | 18 / 0 / 129 |
| `fence_sync` | 28 | 27 / 0 / 1 | 27 / 0 / 1 | 27 / 0 / 1 |
| `get_proc_address` | 209 | 208 / 0 / 0 (1 QualityWarning) | 208 / 0 / 0 (1 QualityWarning) | 208 / 0 / 0 (1 QualityWarning) |
| `image` | 226 | 77 / 0 / 149 | 77 / 0 / 149 | 77 / 0 / 149 |
| `multithread` | 24 | 12 / 0 / 12 | 12 / 0 / 12 | 12 / 0 / 12 |
| `negative_api` | 26 | 25 / 0 / 1 | 25 / 0 / 1 | 25 / 0 / 1 |
| `preserve_swap` | 30 | 12 / 0 / 18 | 12 / 0 / 18 | 12 / 0 / 18 |
| `query_config` | 32 | 31 / 0 / 1 | 31 / 0 / 1 | 31 / 0 / 1 |
| `query_context` | 65 | 17 / 0 / 48 | 17 / 0 / 48 | 17 / 0 / 48 |
| `query_surface` | 126 | 24 / 0 / 102 | 24 / 0 / 102 | 24 / 0 / 102 |
| `render` | 128 | 8 / 4 / 116 | 8 / 4 / 116 | 8 / 4 / 116 |
| `resize` | 12 | 0 / 0 / 12 | 0 / 0 / 12 | 0 / 0 / 12 |
| `reusable_sync` | 23 | 0 / 0 / 23 | 0 / 0 / 23 | 0 / 0 / 23 |
| `robustness.create_context` | 3 | 0 / 0 / 3 | 0 / 0 / 3 | 0 / 0 / 3 |
| `robustness.negative_context` | 3 | 0 / 0 / 3 | 0 / 0 / 3 | 0 / 0 / 3 |
| `surfaceless_context` | 21 | 6 / 0 / 15 | 6 / 0 / 15 | 6 / 0 / 15 |
| `swap_buffers` | 21 | 0 / 0 / 21 | 0 / 0 / 21 | 0 / 0 / 21 |
| `thread_cleanup` | 4 | 3 / 1 / 0 | 3 / 1 / 0 | 3 / 1 / 0 |
| `info` | 5 | 5 / 0 / 0 | 5 / 0 / 0 | 5 / 0 / 0 |
| `robustness.reset_context` | 52 | 0 / 0 / 52 | 0 / 0 / 52 | 0 / 0 / 52 |
| **Total** | 1,661 | 552 / 10 / 1,098 (1 QW) | 552 / 10 / 1,098 (1 QW) | 552 / 10 / 1,098 (1 QW) |

Expected NotSupported, each with dEQP's reason:
- `preserve_swap` window cases: no window config has
  `EGL_SWAP_BEHAVIOR_PRESERVED_BIT` (ruling G11); its pbuffer cases run.
- `resize`: a GBM surface has a fixed size, so the platform claims no
  `CAPABILITY_SET_SURFACE_SIZE`.
- `reusable_sync`: `EGL_KHR_reusable_sync` is not exposed.
- `image` cases dEQP itself skips: the Android native buffer sources
  ("Not Android platform"), and `*_read_pixels` of RGB8 and RGBA8
  sources ("Image format not allowed for glReadPixels", 28), which dEQP
  reads back only from RGBA4, RGB5_A1 and RGB565.
- `image.{create,render_multiple_contexts}.gles2_cubemap_*_texture` (24):
  WebGL 2 cannot sample a cube face as a 2D texture, so
  `glEGLImageTargetTexture2DOES` answers `GL_INVALID_OPERATION` and dEQP
  reports "Creating texture2D from EGLImage type not supported" (Known
  gaps). Their `_read_pixels` twins are among the 28 above.
- The rest are configs the driver does not offer (RGB565, RGBA4444,
  RGB5_A1, and ES 1, ES 3 or VG mixes), reported as "No compatible
  configs found". `swap_buffers` window cases read the screen, and
  `create_surface`'s 6 `eglCreatePlatformWindowSurfaceEXT` cases need
  `EGL_EXT_platform_base` (they pass since slice 7 Task 1, above).

Task 11's triage of the QPA logs confirmed each reason.

**Slice 5 Task 12: EGLImages of GL objects.** The `image` group rerun on
Firefox 155.0, WebKit 26.6 and Chromium 153.0.8010.12 after Task 12
(stream version 19): Pass 77, NotSupported 149, Fail 0 of 226, the same
case for case on all three. Against Task 11, the 126 Fails are 74 Pass
and 52 NotSupported (the reasons above), and
`api.image_target_gles2_{tex2d,renderbuffer}`, NotSupported until the
display listed `EGL_KHR_gl_texture_2D_image`, pass. A rerun of every
family above but `reset_context` on Firefox changed only those 128
`image` cases: Pass 552, Fail 10, NotSupported 1,046, QualityWarning 1.
Evidence: `.context/s5t12/egl-<engine>-image`,
`.context/s5t12/egl-firefox-main`. `kgpu-gl-image.spec.ts` (a texture
image sampled in a second context, written there through a renderbuffer
sibling and read back through a sibling in the first, and an RGBA4
renderbuffer image sampled as a texture) reads exact bytes on all three.

**`functional.robustness.reset_context`, last and alone per engine,** in a
fresh browser profile: all 52 cases were NotSupported on all three engines,
"No matching EGL config found". dEQP-EGL's robustness cases choose an
`EGL_OPENGL_ES3_BIT` window config, and the driver is ES 2.0 only. No
reset was provoked, so whether the host GPU recovers was not observed.

**Not run, and why.**
- `sharing`: `eglCreateContext` with a share context is `EGL_BAD_MATCH`
  (Known gaps, "No sharing"); its 1,272 cases would all report that one
  boundary.
- `buffer_age`, `partial_update`, `negative_partial_update`,
  `swap_buffers_with_damage`: the driver exposes neither
  `EGL_EXT_buffer_age` nor `EGL_KHR_partial_update`.
- `wide_color`, `hdr_metadata`: no wide-color or HDR config or
  colorspace.
- `get_frame_timestamps`, `mutable_render_buffer`: neither
  `EGL_ANDROID_get_frame_timestamps` nor `EGL_KHR_mutable_render_buffer`
  is exposed.
- `native_color_mapping`, `native_coord_mapping`: they read the screen
  (`CAPABILITY_READ_SCREEN_PIXELS`) or native pixmaps, which a GBM
  surface does not have.

`info.extensions` at `a0715638ef` lists
`EGL_ANDROID_native_fence_sync`, `EGL_EXT_create_context_robustness`,
`EGL_EXT_image_dma_buf_import(_modifiers)`, `EGL_KHR_fence_sync`,
`EGL_KHR_gl_{renderbuffer,texture_2D,texture_cubemap}_image`,
`EGL_KHR_image_base`, `EGL_KHR_no_config_context`,
`EGL_KHR_surfaceless_context` and `EGL_KHR_wait_sync`, and none of the
extensions named above.

**dEQP-GLES2 `all` after slice 5.** This was run 2026-11-30 at
`e4cbb1e7bc`, Firefox, then WebKit, then Chromium, with Slice 4b Task 7's
selection and 25-case chunks: every group except `performance` whole, plus
`performance`'s five `#000` chunks. It covers 18,155 cases per engine, and
every chunk exited 0. The table gives Pass / Fail / NotSupported / Crash:

| Engine | Slice 5 | Slice 4b Task 7 |
|---|---|---|
| Firefox | 17,560 / 42 / 548 / 0 (3 CW, 2 QW) | 17,562 / 42 / 549 / 0 (2 QW) |
| WebKit | 17,578 / 23 / 548 / 0 (3 CW, 2 QW, 1 Timeout) | 17,556 / 44 / 549 / 0 (4 CW, 2 QW) |
| Chromium | 17,579 / 23 / 548 / 0 (3 CW, 2 QW) | 17,581 / 23 / 549 / 0 (2 QW) |

Every status that changed from Slice 4b Task 7:
- **`capability.extensions.other.GL_EXT_robustness`: NotSupported to Pass
  on all three engines.** The driver now exposes the extension (Task 4).
- **WebKit `stress.draw`: 21 Fail and 1 CompatibilityWarning to 22
  Pass**, in the full run.
- **WebKit `rasterization.limits.points`: Fail to Pass.**
- **WebKit
  `performance.api.draw_call_batching.buffer_draw_elements.100_draws.1_attribute.1_dynamic_10_triangles`:
  Pass to Timeout** ("case deadline expired"). This is a timing case, and
  it is the chunk's only non-Pass. It was not rerun.
- **`functional.flush_finish.{finish,finish_wait,flush}`: Pass to
  CompatibilityWarning on Firefox and Chromium**, with "Suspicious
  performance behavior". WebKit had the same three warnings in Slice 4b.
  - On every engine, dEQP's logs show that neither the `glFinish` wait nor
    the read after `glFlush` grows with the number of draws. The normalized
    coefficients are within ±0.02 of zero, where dEQP expects more than 0.5.
    So the work is absorbed while the draws are issued, not in the call
    that waits for it.
  - The likely cause on Firefox and Chromium, from the code and the
    Chromium log: each draw stages its client vertices and indices, and
    each staging copy took one of the 64 entries of a submission's buffer
    table, so the driver submitted every 32 draws. Since slice 5 a
    submission retires when the GPU finishes it, so past the throttle's
    eight submissions (ruling F15) each of those submits waited for the
    GPU while dEQP was still issuing draws. Chromium's calibration jumps
    between 32 draws (3.4 ms) and 64 (16.7 ms), where the first such
    submit comes, and its `glFinish` waits stay at 7 to 58 ms from 239 to
    4,803 draws. In Slice 4b, submissions retired when they were issued.
    WebKit's warnings predate the throttle.
  - **Rerun after slice review S1** (stream version 20, 2026-11-30):
    a submission's staging copies share one table entry per 64 KiB, and
    a stream holds at most 16,384 records. `functional.flush_finish#000`, one
    engine at a time: all five cases Pass on Firefox and Chromium (each
    had 3 CompatibilityWarning), and WebKit has 4 Pass and 1
    CompatibilityWarning (`finish`, normalized wait coefficient 0.42
    where dEQP expects more than 0.5; its `glFinish` wait now grows
    from 7 ms to 778 ms across 983 to 9,770 draws). The `finish`
    normalized wait coefficients are 0.96 on Firefox and 1.42 on
    Chromium. A first rerun with the arena alone lost the context with
    `ENOMEM` on all three engines: a 1 MiB stream of client-array draws
    (about 37,000 records) plans in more than the executor's 16 MiB (a
    native measurement: 128 bytes a decoded record, in a vector that
    doubles); with the record bound no engine lost its context.
    Evidence: `.context/s5slice/ff-<engine>` and `ff-<engine>-arena-only`.
  - **After merging develop** (`60ddce55f1`, 2026-11-30): all five cases
    Pass on all three engines, WebKit's `finish` included. dEQP-EGL on
    Firefox gave the same totals as Task 12 (Pass 552, Fail 10,
    NotSupported 1,046, QualityWarning 1, without `reset_context`).
    Evidence: `.context/s5postmerge/`.
  - These cases are a performance heuristic, not a conformance failure.
    `glFinish` still returns only after the work completes (ES 2.0.25
    §5.1).

**F13 set.**
- **Chromium** `performance.blend#000` and `performance.texture#000`:
  13 and 25 Pass in the performance run.
  - Neither chunk reported a page or console error.
  - The chunks after `blend#000` ran in the same browser with no loss. In
    Slice 4b the loss came 150 s after `blend#000`'s last case.
  - `texture#000` was the run's last chunk, and the browser closed about
    a minute after its last case. A loss as late as Slice 4b's (300 s)
    would not have been observed.
  - Retirement now waits for the GPU to finish, so the backlog that Slice
    4b blamed for the loss is bounded: the throttle holds about eight
    submissions per context in flight (ruling F15). One submission can
    still carry up to 1 MiB of stream, tens of thousands of buffer-object
    draws.
- **WebKit** `performance.texture#000`, then `stress.draw` in the same
  browser: 25 and 22 Pass, with no context loss.

Summaries: `.context/s5t11/gles2-<engine>-{all,perf}/`,
`.context/s5t11/gles2-webkit-f13/`, family table
`.context/s5t11/gles2-table.md`.

### Slice 5 Task 7: the flip uniform and BO listing on pbuffers

Run 2026-11-29 on Playwright headless Firefox 155.0, with
Slice 4b Task 7's 25-case chunks (`KANDELO_CTS_CHUNK_SIZE=25`), at
`6bc97b745c`. Every emitted program now declares the flip uniform and the
driver reports 254 and 222 uniform vectors (ruling G9); no pbuffer is
flipped, so every status must equal Slice 4b Task 7's. GPU executor
`d6a9e919…`, `libkandelo_gl.a` `fa91d175…` (1,836,364 B), sha256
prefixes.

- `functional.fbo` chunks `#015` to `#028`, which hold every
  `functional.fbo.render` case: 336 cases, 181 Pass and 155
  NotSupported, 0 Fail.
- `functional.shaders` chunks `#000`, `#001` and `#046`, which hold
  `builtin_variable.fragcoord_w`, `fragcoord_xyz`, `frontfacing`,
  `pointcoord` and the seven `fragdata` cases: 75 Pass.
- All 411 statuses equal Slice 4b Task 7's Firefox results.

Summaries: `.context/s5t7/deqp-ff-fbo/`, `.context/s5t7/deqp-ff-shaders/`.

### Slice 5 Task 3: one error check per context run

Run 2026-11-29 on Playwright headless Firefox 155.0, with
Slice 4b Task 7's 25-case chunks (`KANDELO_CTS_CHUNK_SIZE=25`,
`KANDELO_CTS_MAX_ATTEMPTS=60`), so chunk ids match its record. The build
drains WebGL's error flags once per context run, releases every binding at
each run's end, and posts a run's readbacks only once its check passes
(ruling G4, `a62f4d905c`). Artifacts: `deqp-gles2` `445dab3a…`
(17,030,333 B), `libkandelo_gl.a` `918d42b7…` (1,764,848 B), kernel
`0c17f69d…` and GPU executor `f497d66d…` (101,396 B), all sha256
prefixes.

- Selector `functional.fragment_ops,functional.uniform_api,functional.negative_api`:
  3,436 cases in 138 chunks, 3,427 Pass and 9 NotSupported
  (`negative_api`), 0 Fail, 0 Crash, every case on its first attempt.
- `functional.shaders` chunk `#157`, 25 `shaders.operator` cases: 25 Pass.
- All 3,461 statuses equal Slice 4b Task 7's Firefox results for the same
  cases.

Summaries: `.context/s5t3-deqp-ff/`.

### Slice 5 Task 2: readbacks through the kernel worker, and the submission throttle

Run 2026-11-29 on Playwright headless Firefox 155.0 and Chromium
153.0.8010.12, one engine at a time, with the runner's
default 100-case chunks. The build has the driver's submission throttle
(ruling F15, `df796c445b`) and readbacks posted by the GPU worker and
written by the kernel worker (ruling G5, `5d3b58bafc`). Artifacts:
`deqp-gles2` `a85f5e6d…` (17,030,333 B), `libkandelo_gl.a` `918d42b7…`
(1,764,848 B), kernel `654c6857…` (3,475,631 B) and GPU executor
`4c21a854…` (94,982 B), all sha256 prefixes.

- **Readbacks still work (Firefox).** `functional.read_pixels#000` and
  `functional.fbo#003` to `#007` (selector
  `functional.read_pixels,functional.fbo`), which hold every
  `functional.fbo.render` case: 419 cases, 264 Pass, 155 NotSupported,
  0 Fail, 0 Crash. All 419 statuses equal Slice 4b Task 7's Firefox
  results for the same cases.
- **The throttle makes `performance.blend` honest (Chromium).**
  `KANDELO_CTS_CHUNKS='dEQP-GLES2.performance.blend#000'` with selector
  `performance`: 13/13 Pass in one attempt. The fill rates are 6.0 to
  10.3 GPix/s (6,001 to 10,312 MPix/s, median 7,727), where Slice 5 Task
  1 measured 40.2 to 45.0 TPix/s. The chunk took 46.6 s, 3.5 s of it
  after entering its last case, against 166.6 s and 135.8 s in Task 1:
  the long exit tail is gone, as expected once at most about eight
  submissions per context are in flight. `performance.texture#000` was
  not rerun.

### Slice 5 Task 1: the F13 chunks with retirement on GPU completion

Run 2026-11-29 on Playwright headless Chromium 153.0.8010.12 and WebKit
26.6, one engine at a time, with the runner's default
100-case GLES2 chunks (Slice 4b Task 7 used 25, so `performance.texture#000`
here is 100 cases, not 25). The build is Task 1's commit, which makes
kernel-executor protocol 2, so a submission retires when its batch's
WebGL fence signals. The runs predate the commit's last edit, which
counts a record's payload in the GPU worker's record splitter
(`host/src/kgpu/records.ts`) and changes nothing for these payload-free
records.

- **Chromium:** `KANDELO_CTS_CHUNKS='dEQP-GLES2.performance.blend#000,dEQP-GLES2.performance.texture#000'`
  with selector `performance`.
- **WebKit:** `KANDELO_CTS_CHUNKS='dEQP-GLES2.performance.texture#000,dEQP-GLES2.stress.draw#000'`
  with selector `all`, both chunks in one browser.

Artifacts: `deqp-gles2` `5769f0aa…` (16,967,655 B), `libkandelo_gl.a`
`c44581d8…` (1,710,492 B), kernel `3042dfb0…` (3,475,631 B) and GPU
executor `dc868bdd…` (94,735 B), all sha256 prefixes.

| Engine | Chunk | Cases | P / F / NS / C | Chunk wall time | After the last case |
|---|---|---:|---|---:|---:|
| Chromium 153 | `performance.blend#000` | 13 | 13 / 0 / 0 / 0 | 166.6 s | 135.8 s |
| Chromium 153 | `performance.texture#000` | 100 | 100 / 0 / 0 / 0 | 622.9 s | 2.2 s |
| WebKit 26.6 | `performance.texture#000` | 100 | 100 / 0 / 0 / 0 | 277.8 s | 2.0 s |
| WebKit 26.6 | `stress.draw#000` | 22 | 22 / 0 / 0 / 0 | 6.1 s | 0.4 s |

What this shows:

- **No WebGL context was lost.** Every chunk exited with code 0 in one
  attempt, with no page or console errors. In Slice 4b Task 7, Chromium
  lost its context 150 s and 300 s after these performance chunks, and
  WebKit's `stress.draw` failed 21 of 22 after a loss that followed
  `performance.texture#000`. Here WebKit's `stress.draw` passes 22 of 22
  straight after a 100-case `performance.texture#000`.
- **The backlog is still queued.** In the pinned VK-GL-CTS source
  (`a119e62de3bb38dae67f05abee8acd011e0c729c`), dEQP's performance
  measurer times the interval between the starts of successive
  `render()` calls (`modules/glshared/glsShaderPerformanceMeasurer.cpp`
  lines 281 and 296, `recordIteration(renderStartTime -
  m_prevRenderStartTime)`). `render()` (lines 266 to 275) sets the
  viewport and issues `glDrawElements` calls; it makes no readback and
  no `glFinish`. Between iterations the GLES2 package calls
  `RenderContext::postIterate()` (`modules/gles2/tes2TestPackage.cpp`
  line 105), which for a pbuffer, with no native window, is only
  `glFlush` (`framework/egl/egluGLContextFactory.cpp` lines 540 and 620
  to 621). So nothing in the measured loop waits for the GPU. A real
  driver bounds such a queue with backpressure; at the time of this run
  kgpu applied none to pbuffer rendering (swap throttling, ruling G11,
  covers window surfaces; ruling F15 later added a submission throttle).
  So `performance.blend` still reports 40.2 to 45.0 TPix/s (median
  42.2), as before, not the below-1-TPix/s the plan expected.
- **The backlog now completes.** Chromium's blend chunk spent 135.8 s
  after entering its last case before the program exited. That was not
  traced. The likely cause is the exit waiting for the queued work to
  retire, since a process with work in flight is published as exited only
  once it retires; Slice 4b's renderer lost its context in about that
  window instead.
- **`glFinish` itself now waits for completion.** That is pinned by
  `host/test/kgpu-host.test.ts` `glfinish_waits_for_gpu_completion`, which
  is not a dEQP result. dEQP's `functional.flush_finish` group was not
  rerun.

### Slice 4b Task 7: the whole suite on three engines

Run 2026-11-29 on Playwright headless Firefox 155.0, WebKit 26.6 and
Chromium 153.0.8010.12, one engine at a time in that order,
25-case chunks, `KANDELO_CTS_MAX_ATTEMPTS=60`. The selector was `all`
(19,825 cases), with one exception. The `performance` group runs about 22 s
a case on this stack, about 10 hours an engine, so each of its five
subgroups ran one 25-case chunk (`#000`). That is 113 of its 1,783 cases,
and 18,155 cases per engine in all. Every other group ran whole.

Two driver defects were found and fixed during the runs (below), so the
engines did not all run one build:

- **Firefox** ran the whole selection at `cd3d6affd9`. It then reran
  `buffer`, `draw` and `performance.shader#000` after the first fix
  (`18bff107bb`), and `rasterization`, `clipping` and `draw` after the
  second (`d8add63de6`).
- **WebKit** ran the whole selection at `18bff107bb`, then reran
  `rasterization`, `clipping` and `draw` at `d8add63de6`.
- **Chromium** ran the whole selection at `d8add63de6`.

The final artifacts are `deqp-gles2` `891765af…` (16,965,419 B) and
`libkandelo_gl.a` 1,708,810 B. The kernel (`bb8c9227…`) and GPU executor
(`64ea4d24…`) are unchanged since Task 6c. Where a case ran more than once,
the table gives its last result, except as marked.

| Family | Cases | Firefox 155.0 P / F / NS / C | WebKit 26.6 P / F / NS / C | Chromium 153 P / F / NS / C |
|---|---:|---|---|---|
| `accuracy.interpolation` | 32 | 32 / 0 / 0 / 0 | 32 / 0 / 0 / 0 | 32 / 0 / 0 / 0 |
| `accuracy.texture` | 164 | 164 / 0 / 0 / 0 | 164 / 0 / 0 / 0 | 164 / 0 / 0 / 0 |
| `capability.extensions` | 78 | 2 / 0 / 76 / 0 | 2 / 0 / 76 / 0 | 2 / 0 / 76 / 0 |
| `capability.limits` | 10 | 10 / 0 / 0 / 0 | 10 / 0 / 0 / 0 | 10 / 0 / 0 / 0 |
| `functional.attribute_location` | 57 | 57 / 0 / 0 / 0 | 57 / 0 / 0 / 0 | 57 / 0 / 0 / 0 |
| `functional.buffer` | 49 | 49 / 0 / 0 / 0 | 49 / 0 / 0 / 0 | 49 / 0 / 0 / 0 |
| `functional.clip_control` | 8 | 0 / 0 / 8 / 0 | 0 / 0 / 8 / 0 | 0 / 0 / 8 / 0 |
| `functional.clipping` | 602 | 594 / 0 / 8 / 0 | 594 / 0 / 8 / 0 | 594 / 0 / 8 / 0 |
| `functional.color_clear` | 19 | 19 / 0 / 0 / 0 | 19 / 0 / 0 / 0 | 19 / 0 / 0 / 0 |
| `functional.debug_marker` | 3 | 0 / 0 / 3 / 0 | 0 / 0 / 3 / 0 | 0 / 0 / 3 / 0 |
| `functional.default_vertex_attrib` | 40 | 40 / 0 / 0 / 0 | 40 / 0 / 0 / 0 | 40 / 0 / 0 / 0 |
| `functional.depth_range` | 28 | 28 / 0 / 0 / 0 | 28 / 0 / 0 / 0 | 28 / 0 / 0 / 0 |
| `functional.depth_stencil_clear` | 11 | 11 / 0 / 0 / 0 | 11 / 0 / 0 / 0 | 11 / 0 / 0 / 0 |
| `functional.dither` | 20 | 20 / 0 / 0 / 0 | 20 / 0 / 0 / 0 | 20 / 0 / 0 / 0 |
| `functional.draw` | 101 | 101 / 0 / 0 / 0 | 101 / 0 / 0 / 0 | 101 / 0 / 0 / 0 |
| `functional.fbo` | 711 | 487 / 0 / 224 / 0 | 487 / 0 / 224 / 0 | 487 / 0 / 224 / 0 |
| `functional.flush_finish` | 5 | 5 / 0 / 0 / 0 | 2 / 0 / 0 / 0 (3 CW) | 5 / 0 / 0 / 0 |
| `functional.fragment_ops` | 1,923 | 1,923 / 0 / 0 / 0 | 1,923 / 0 / 0 / 0 | 1,923 / 0 / 0 / 0 |
| `functional.implementation_limits` | 16 | 16 / 0 / 0 / 0 | 16 / 0 / 0 / 0 | 16 / 0 / 0 / 0 |
| `functional.lifetime` | 33 | 33 / 0 / 0 / 0 | 33 / 0 / 0 / 0 | 33 / 0 / 0 / 0 |
| `functional.light_amount` | 19 | 19 / 0 / 0 / 0 | 19 / 0 / 0 / 0 | 19 / 0 / 0 / 0 |
| `functional.multisample` | 16 | 0 / 0 / 16 / 0 | 0 / 0 / 16 / 0 | 0 / 0 / 16 / 0 |
| `functional.multisampled_render_to_texture` | 1 | 0 / 0 / 1 / 0 | 0 / 0 / 1 / 0 | 0 / 0 / 1 / 0 |
| `functional.negative_api` | 246 | 237 / 0 / 9 / 0 | 237 / 0 / 9 / 0 | 237 / 0 / 9 / 0 |
| `functional.polygon_offset` | 14 | 14 / 0 / 0 / 0 | 14 / 0 / 0 / 0 | 14 / 0 / 0 / 0 |
| `functional.prerequisite` | 3 | 3 / 0 / 0 / 0 | 3 / 0 / 0 / 0 | 3 / 0 / 0 / 0 |
| `functional.rasterization` | 52 | 41 / 0 / 9 / 0 (2 QW) | 41 / 0 / 9 / 0 (2 QW) | 41 / 0 / 9 / 0 (2 QW) |
| `functional.read_pixels` | 8 | 8 / 0 / 0 / 0 | 8 / 0 / 0 / 0 | 8 / 0 / 0 / 0 |
| `functional.shader_api` | 38 | 38 / 0 / 0 / 0 | 38 / 0 / 0 / 0 | 38 / 0 / 0 / 0 |
| `functional.shaders` | 10,252 | 10,239 / 13 / 0 / 0 | 10,251 / 1 / 0 / 0 | 10,251 / 1 / 0 / 0 |
| `functional.state_query` | 396 | 396 / 0 / 0 / 0 | 396 / 0 / 0 / 0 | 396 / 0 / 0 / 0 |
| `functional.texture` | 976 | 834 / 29 / 113 / 0 | 841 / 22 / 113 / 0 | 841 / 22 / 113 / 0 |
| `functional.uniform_api` | 1,267 | 1,267 / 0 / 0 / 0 | 1,267 / 0 / 0 / 0 | 1,267 / 0 / 0 / 0 |
| `functional.vertex_arrays` | 571 | 571 / 0 / 0 / 0 | 571 / 0 / 0 / 0 | 571 / 0 / 0 / 0 |
| `info.extensions` | 1 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 |
| `info.render_target` | 1 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 |
| `info.renderer` | 1 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 |
| `info.shading_language_version` | 1 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 |
| `info.vendor` | 1 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 |
| `info.version` | 1 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 | 1 / 0 / 0 / 0 |
| `performance.api` | 25 of 346 | 25 / 0 / 0 / 0 | 25 / 0 / 0 / 0 | 25 / 0 / 0 / 0 |
| `performance.blend` | 13 | 13 / 0 / 0 / 0 | 13 / 0 / 0 / 0 | 13 / 0 / 0 / 0 ‡ |
| `performance.compiler` | 25 of 368 | 25 / 0 / 0 / 0 | 25 / 0 / 0 / 0 | 25 / 0 / 0 / 0 |
| `performance.shader` | 25 of 856 | 25 / 0 / 0 / 0 | 25 / 0 / 0 / 0 | 25 / 0 / 0 / 0 |
| `performance.texture` | 25 of 200 | 25 / 0 / 0 / 0 | 25 / 0 / 0 / 0 | 25 / 0 / 0 / 0 ‡ |
| `stress.draw` | 22 | 22 / 0 / 0 / 0 | 0 / 21 / 0 / 0 (1 CW) † | 22 / 0 / 0 / 0 |
| `stress.long` | 28 | 28 / 0 / 0 / 0 | 28 / 0 / 0 / 0 | 28 / 0 / 0 / 0 |
| `stress.memory` | 80 | 0 / 0 / 80 / 0 | 0 / 0 / 80 / 0 | 0 / 0 / 80 / 0 |
| `stress.special_float` | 21 | 19 / 0 / 2 / 0 | 19 / 0 / 2 / 0 | 19 / 0 / 2 / 0 |
| `stress.vertex_arrays` | 116 | 116 / 0 / 0 / 0 | 116 / 0 / 0 / 0 | 116 / 0 / 0 / 0 |
| **Total** | 18,155 run of 19,825 | 17,562 / 42 / 549 / 0 (2 QW) | 17,556 / 44 / 549 / 0 (4 CW, 2 QW) | 17,581 / 23 / 549 / 0 (2 QW) |

† WebKit's `stress.draw`: 21 Fail and 1 CompatibilityWarning in the full
run, all 22 passing when the chunk was rerun alone (see below).
‡ Chromium lost its WebGL context after the last case of these chunks
(see below).

Wall time to the last chunk:

- **Firefox: 6,758 s.** That is 5,704 s for everything before the
  `performance` group plus `performance.api#000`, then 1,054 s for `stress`,
  one lost chunk and the performance samples. It includes about 200 s of
  rerunning `performance.api#000`, and it shared the machine with this
  task's native tests and rebuild.
- **WebKit: 3,838 s.**
- **Chromium: 3,378 s.** The job took 4,120 s to exit, because Playwright
  stalled after the last chunk and was stopped once every chunk's result
  was on disk.

The machine was shared with other sessions' jobs throughout.

**Failures by class:**

- **Seamless cube filtering, a WebGL 2 boundary: 23 cases on every
  engine.** These are `texture.mipmap.cube` 6, `texture.vertex.cube` 16 and
  `shaders.texture_functions.vertex.texturecubelod`. They are the same 23
  on all three engines (Known gaps).
- **Firefox only: 19 cases.**
  - 12 `shaders.invariance` cases
    ([`FIREFOX-INVARIANT-POSITION-IGNORED`](../../tests/runtime-workarounds/FIREFOX-INVARIANT-POSITION-IGNORED/entry.md),
    confirmed).
  - 7 projected-mipmap cases: `texture.mipmap.2d.projected` 6 and
    `mipmap.cube.projected.nearest_linear`. These are suspected engine
    behavior: they pass on WebKit and Chromium from the same binary, with
    no standalone reproduction.
  - These 42 Firefox failures are identical, case for case, to Tasks 6
    and 6b.
- **WebKit `stress.draw`, 21 Fail: a WebGL context loss.**
  - The chunk's first case, `unaligned_data.draw_elements.indices.unaligned_buffer.index_short`,
    ran 16 s, and the GPU worker reported "WebGL context lost". That case
    ended as a CompatibilityWarning.
  - After a renderer loss, kgpu stays down for the machine's life (the
    architecture's Known gaps: restart is not public). So every later case
    of the chunk failed at its first `glCreateShader`.
  - The chunk passed 22/22 when rerun alone, and its first case passed
    alone too.
  - The chunk ran straight after `performance.texture#000` in the same
    browser. The likely cause is that chunk's queued GPU work (see the
    Chromium losses below). That is an inference: it is not reproduced.
- **WebKit `flush_finish`, 3 CompatibilityWarning.** These are
  "Suspicious performance behavior" from dEQP's timing heuristics for
  `glFlush` and `glFinish`. They pass on Firefox and Chromium.
- **Chromium `performance.blend#000` and `performance.texture#000`.**
  - Every case passed, then the WebGL context was lost 150 s and 300 s
    after the last case started. This reproduced on a rerun of both
    chunks.
  - The likely cause, not shown by a reproduction, is the stack's
    retirement rule. A submission retires when
    the executor has issued it to WebGL, not when the GPU has finished it,
    so `glFinish` returns before the work is complete (ES 2.0.25 §5.1
    requires completion). dEQP's performance calibration therefore queues
    far more GPU-bound work than it times. For example, 5,500 blended
    512x512 draws per frame are reported as 43 TPix/s.
  - Chromium's GPU process then works through that backlog and gives up
    the context.
  - So the `performance` group's numbers are not real on this stack.
    Retiring work on GPU completion belongs to slice 5's fences (design,
    Fences).

**Driver defects found and fixed in Task 7:**

1. **Widened indices were restaged on every draw** (`18bff107bb`). Firefox
   `performance.shader#000` gave two ResourceErrors, "glGetError() returned
   GL_OUT_OF_MEMORY". Its 256x256 grid's u16 indices reach 65535, so each
   draw widened and staged 1.5 MB, held until it retired. An element
   buffer now keeps one widened copy. After the fix, `buffer`, `draw` and
   `performance.shader#000` pass, 175 of 175 on Firefox.
2. **`gl_PointSize` was not clamped to the reported range** (`d8add63de6`).
   WebKit `rasterization.limits.points` drew a size-80 point unclamped,
   because the driver reports `[1, 64]` but the renderer's own range is
   larger. The vertex wrapper now clamps it (§3.3). After the fix,
   `rasterization`, `clipping` and `draw` pass on WebKit and Firefox:
   736 Pass, 17 NS and 2 QualityWarning each.

Also fixed: the WebGL 2 backend no longer logs a program create that fails
after the renderer is lost as "WebGL refused" (`69c118a056`). The Chromium
reruns above still log two such lines. In both, the compile failed with an
empty info log before WebGL reported the context lost.

**No engine refused an emitted program for a reason in the program.** The
only refusal lines in any run are those two compiles on Chromium. They are
two trivial shaders that compile elsewhere in the same run, they failed
with empty info logs, and the context was lost right after each.

**NotSupported** is the same 549 on every engine:

- **capability.extensions 76:** extensions not exposed.
- **fbo 224:** as in Task 6.
- **texture 113:** compressed formats and `GL_OES_texture_half_float`.
- **stress.memory 80:** "OOM tests disabled", the runner's default.
- **The rest, 56:**
  - negative_api 9;
  - clipping 8 and rasterization 9 (wide lines);
  - multisample 16 and multisampled_render_to_texture 1;
  - clip_control 8 and debug_marker 3 (extensions not exposed);
  - stress.special_float 2 (half-float color buffers).

Evidence: `.context/s4bt7-kgpu-cts/` of the producing worktree holds, per
run:

- `summary.json`, `cases.tsv.gz`, the runner log and the per-chunk records
  (`chunks.tgz`);
- the QPA logs of the cases discussed above;
- `table.py`, which builds this table, and `run-all.sh`;
- `engine-chunks.txt`, the chunk list.

### Slice 4b Task 6c: fragment operations with constant blend folding (Firefox only)

Run 2026-11-29 at commit `68693f166d`, after conflicting constant blend
factors were folded into the fragment shader (ruling F12, stream version
16), on Playwright headless Firefox 155.0, 25-case chunks,
`KANDELO_CTS_MAX_ATTEMPTS=60`. Artifacts: `deqp-gles2` `6c2e256d…`
(16,962,810 B), kernel `bb8c9227…`, GPU executor `64ea4d24…`,
`libkandelo_gl.a` `4345082b…` (1,705,788 B, 154 B more than Task 6b's).
`implementation_limits` and `state_query` ran again because the driver
now reports one fragment uniform vector fewer (223).

| Family | Cases | Firefox P / F / NS / C | Task 6b | Wall time (s) |
|---|---:|---|---|---:|
| `functional.fragment_ops` | 1,923 | 1,923 / 0 / 0 / 0 | 1,830 / 93 | 527 |
| `functional.implementation_limits` | 16 | 16 / 0 / 0 / 0 | 16 / 0 | 35 |
| `functional.state_query` | 396 | 396 / 0 / 0 / 0 | not run | 56 |

By `fragment_ops` subgroup: `blend` 1,060 / 1,060, `random` 100 / 100,
`interaction` 100 / 100, `depth_stencil.stencil_ops` 512 / 512,
`depth_stencil.stencil_depth_funcs` 81 / 81, `depth_stencil.random` 25 /
25, `depth_stencil.write_mask` 3 / 3, `stencil` 17 / 17, `depth` 8 / 8
and `scissor` 17 / 17. Every case passed on its first attempt.

- **The 93 F5 cases pass**: the 24
  `blend.equation_src_func_dst_func.*` cases that mix the constant
  families, and the 69 `random` and `interaction` cases that drew such a
  blend. No other failure was behind them.
- **Not rerun:** the other rendering families, and any engine but
  Firefox. Every emitted fragment shader that writes a color now has a
  wrapper `main` that clamps and scales its output; Firefox's translator
  and glslang (the emitter oracle) are the only compilers that have seen
  it.

### Slice 4b Task 6b: fragment operations after stencil and depth emulation (Firefox only)

Run 2026-11-29 at commit `aab6af73a2`, after two-sided stencil was drawn
in two passes (ruling F10, `c727d42bb0`) and the reversed depth range
emulated (ruling F11, `de08e25917`), on Playwright headless Firefox 155.0,
25-case chunks, `KANDELO_CTS_MAX_ATTEMPTS=60`. Artifacts: `deqp-gles2`
`2baaf356…` (16,963,258 B), kernel `18bd6707…`, GPU executor `f512bcb0…`
(unchanged from Task 6), `libkandelo_gl.a` `da74747e…` (1,705,634 B,
3,018 B more than Task 6's). `shaders` and `implementation_limits` ran
again because every emitted vertex shader now has a wrapper `main` and
the driver reports one vertex uniform vector fewer (255).

| Family | Cases | Firefox P / F / NS / C | Task 6 | Wall time (s) |
|---|---:|---|---|---:|
| `functional.fragment_ops` | 1,923 | 1,830 / 93 / 0 / 0 | 1,087 / 836 | 494 |
| `functional.depth_range` | 28 | 28 / 0 / 0 / 0 | 20 / 8 | 50 |
| `functional.implementation_limits` | 16 | 16 / 0 / 0 / 0 | not run | 38 |
| `functional.shaders` | 10,252 | 10,239 / 13 / 0 / 0 | 10,237 / 15 | 1,576 |

By `fragment_ops` subgroup: `depth_stencil.stencil_ops` 512 / 512,
`depth_stencil.stencil_depth_funcs` 81 / 81, `depth_stencil.random` 25 /
25, `depth_stencil.write_mask` 3 / 3, `stencil` 17 / 17, `depth` 8 / 8,
`scissor` 17 / 17, `blend` 1,036 / 1,060, `random` 71 / 100 and
`interaction` 60 / 100.

- **The stencil-faces boundary's 812 cases.** The 612 `depth_stencil`
  cases it refused all pass. Of the 200 `random` and
  `interaction.basic_shader` cases, 131 pass. The other 69 fail on the
  remaining F5 boundary: replaying each failing case's logged GL calls,
  the failing iteration reports `GL_INVALID_OPERATION` from `glGetError`
  in every one, and every one draws a quad with a constant-color factor
  against a constant-alpha one under a blend color whose RGB is not its
  alpha (40 `interaction` "Rendering failed: glGetError() returned
  GL_INVALID_OPERATION", 23 `random` "Image comparison failed" and 6
  `random` "GL error"). The two-pass approximation shows in no case: each
  dEQP quad is one draw of two triangles with one facing.
- **`fragment_ops` now fails only on F5**: those 69 and the 24
  `blend.equation_src_func_dst_func.*` cases. Task 6 counted 17 of the
  200 under F5 because a refused stencil draw ended each case before its
  later draws were logged.
- **The reversed depth range's 10 cases pass**: the 8 `depth_range`
  cases and `shaders.builtin_variable.depth_range_{vertex,fragment}`.
- **Unchanged:** the 12 Firefox `invariant gl_Position` cases
  ([`FIREFOX-INVARIANT-POSITION-IGNORED`](../../tests/runtime-workarounds/FIREFOX-INVARIANT-POSITION-IGNORED/entry.md)).
  The 13th `shaders` failure is
  `texture_functions.vertex.texturecubelod`, the seamless cube boundary.
  No other case changed: the vertex-shader wrapper and the 255-vector
  limit pass everywhere else in `shaders`, and in
  `implementation_limits`.

`fragment_ops` took 494 s against Task 6's 236 s. The cases the
boundaries refused used to end at the first refused draw; they now draw
every iteration, some twice (F10). `shaders` took 1,576 s against 1,308 s
and 1,179 s, on a machine shared with other sessions. The per-draw cost is
not measured (Task 7).

Not run for Task 6b: the other 16 rendering families, WebKit and
Chromium. The F11 wrapper reaches every program, so their Task 6 results
predate it. Evidence: `.context/s4bt6b-kgpu-cts/` of the producing
worktree holds each family's `summary.json`, `cases.tsv` and runner log,
and `f5_attribution.py`, the replay above.

### Slice 4b Task 6: rendering families (Firefox only)

Run 2026-11-28 at commit `905af6254f` (slice 4b's draws, with the fixes
below), on Playwright headless Firefox 155.0, 25-case chunks,
`KANDELO_CTS_MAX_ATTEMPTS=60`, one family at a time in the order below.
Artifacts: `deqp-gles2` `47759484…` (`62885c40…` as converted for the
memory group), kernel `0b82c847…`, GPU executor `f512bcb0…`, data
`fdfc40b9…`, `libkandelo_gl.a` `6a14c757…` (1,702,616 B). WebKit and
Chromium ran only the cross-checks named below.

| Family | Cases | Firefox P / F / NS / C | Wall time (s) |
|---|---:|---|---:|
| `functional.shaders` | 10,252 | 10,237 / 15 / 0 / 0 | 1,308 |
| `functional.uniform_api` | 1,267 | 1,267 / 0 / 0 / 0 | 116 |
| `functional.vertex_arrays` | 571 | 571 / 0 / 0 / 0 | 411 |
| `functional.draw` | 101 | 101 / 0 / 0 / 0 | 76 |
| `functional.fragment_ops` | 1,923 | 1,087 / 836 / 0 / 0 | 236 |
| `functional.texture` | 976 | 834 / 29 / 113 / 0 | 315 |
| `functional.fbo` | 711 | 487 / 0 / 224 / 0 | 96 |
| `functional.clipping` | 602 | 594 / 0 / 8 / 0 | 98 |
| `functional.rasterization` | 52 | 41 / 0 / 9 / 0 | 52 |
| `functional.default_vertex_attrib` | 40 | 40 / 0 / 0 / 0 | 70 |
| `functional.buffer` | 49 | 49 / 0 / 0 / 0 | 70 |
| `functional.lifetime` | 33 | 33 / 0 / 0 / 0 | 39 |
| `functional.depth_range` | 28 | 20 / 8 / 0 / 0 | 41 |
| `functional.dither` | 20 | 20 / 0 / 0 / 0 | 39 |
| `functional.light_amount` | 19 | 19 / 0 / 0 / 0 | 35 |
| `functional.polygon_offset` | 14 | 14 / 0 / 0 / 0 | 34 |
| `functional.depth_stencil_clear` | 11 | 11 / 0 / 0 / 0 | 46 |
| `functional.read_pixels` | 8 | 8 / 0 / 0 / 0 | 38 |
| `functional.flush_finish` | 5 | 5 / 0 / 0 / 0 | 186 |
| `functional.multisample` | 16 | 0 / 0 / 16 / 0 | 39 |
| **Total** | 16,698 | 15,438 / 888 / 370 / 0 | 3,345 |

P is Pass, F Fail, NS NotSupported and C Crash. No case crashed, timed
out or went missing. The `shaders` wall time includes about seven minutes
shared with a concurrent `scripts/build-programs.sh`; the first pass
(below) took 1,179 s alone. No chunk came near its deadline, so per-draw
cost is not a limit at this size; it is not measured. `rasterization` also has two QualityWarning cases
(`interpolation.basic.lines` and `interpolation.projected.lines`:
"Interpolation was calculated using projected coordinateds"), which are
not Pass and not failures.

**Every remaining failure is classified**, as a WebGL 2 boundary or an
engine defect. None is a driver, emitter, executor or backend defect
known to us:

- **Stencil faces, 812 cases (boundary).**
  `fragment_ops.depth_stencil.{stencil_depth_funcs, stencil_ops, random,
  write_mask}` (612) fail with `GL_INVALID_OPERATION` after a draw:
  dEQP gives the face it does not draw reference 0 and value mask 0
  (`es2fDepthStencilTests.cpp`), so front and back differ and the driver
  refuses the polygon draw (WebGL 1.0 §6.10, Known gaps). Every one of the
  100 `fragment_ops.random.*` and 100 `fragment_ops.interaction.basic_shader.*`
  cases draws at least once in such a state, or under the blend boundary
  next: replaying each case's logged GL calls finds a differing-faces
  draw in 197 and a constant-color/constant-alpha blend in 17 (14 both).
  Whether these 200 would pass without the boundary is not known.
- **Constant-color blending, 24 cases (boundary, F5).**
  `fragment_ops.blend.equation_src_func_dst_func.*_constant_{color,alpha}_*`
  mix the two families in one RGB pair under a blend color whose RGB is
  not its alpha. The draw is refused (Known gaps), so the image differs.
- **Reversed depth range, 10 cases (boundary).** `depth_range.compare.*`
  and `depth_range.write.*` for `0_8_to_third`, `half_to_zero`,
  `one_to_half` and `reverse` (8), and
  `shaders.builtin_variable.depth_range_{fragment,vertex}` (2), set near
  past far with the depth test on or read `gl_DepthRange`, and are
  refused (WebGL 1.0 §6.12, Known gaps).
- **Seamless cube filtering, 23 cases (boundary).**
  `texture.mipmap.cube.{basic,bias,projected}.linear_{linear,nearest}`
  (6), `texture.vertex.cube.{filtering,wrap}.*` with a `LINEAR` filter
  (16), and `shaders.texture_functions.vertex.texturecubelod` (1). ES
  3.0.6 §3.8.9.1 filters cube maps seamlessly, across face edges, and
  WebGL 2 cannot turn that off; ES 2.0.25 §3.7.7 filters each face alone,
  which dEQP's reference does. The evidence is that the errors lie only
  along the drawn faces' edges (Chromium's error mask) while 2D `LINEAR`
  mipmapping passes, and that every `NEAREST` cube case passes. Chromium
  153 and WebKit 26.6 fail the same 23 cases, but that agreement comes
  from the same driver and stream, so it does not clear Kandelo by
  itself.
- **`invariant gl_Position` not honored on Firefox, 12 cases (engine
  defect, confirmed).** `shaders.invariance.{highp,mediump}.
  {common_subexpression_1,2,3, loop_4}` and `lowp.{common_subexpression_1,
  2,3, loop_1}` find variance in window z between two invariant vertex
  shaders. The emitted shaders declare `invariant gl_Position;` and
  compute it with the same expression. A standalone WebGL 2 page with no
  Kandelo code (self-judging, after `common_subexpression_1`) reproduces
  it on Firefox 155.0 on macOS, renderer "Apple M1, or similar" (4,646
  variant pixels), and not on Chromium 153.0.8010.12 or WebKit 26.6, and
  dEQP's 12 cases pass on both of those. Only that shape is reproduced
  standalone; the other 11 cases are attributed to the same defect.
  There is no workaround; the confirmed entry is
  [`FIREFOX-INVARIANT-POSITION-IGNORED`](../../tests/runtime-workarounds/FIREFOX-INVARIANT-POSITION-IGNORED/entry.md)
  (recorded after this run).
- **Projected mipmapping on Firefox, 7 cases (engine defect,
  confirmed).** `texture.mipmap.2d.projected.{linear_linear_clamp,
  linear_nearest_mirror, linear_nearest_repeat, nearest_linear_clamp,
  nearest_linear_repeat, nearest_nearest_mirror}` (6) and
  `texture.mipmap.cube.projected.nearest_linear` (1) find 31 or so pixels
  outside dEQP's LOD bounds on Firefox and pass on Chromium and WebKit,
  from the same `deqp-gles2.wasm` and stream. A standalone WebGL 2 page
  with no Kandelo code (self-judging, a port of dEQP's verifier) later
  reproduced it on Firefox 159.0 on macOS, and not on Chromium
  159.0.8154.6 or WebKit 27.2: on the pixels along the edge a quad's two
  triangles share, Firefox's level of detail is up to 0.66 below the
  lower bound OpenGL ES 3.0.6 §3.8.10.1 places on any approximation of
  the scale factor. That settles the open alternative this run left, that
  Firefox's approximation might be one the specification permits. There
  is no workaround; the confirmed entry is
  [`FIREFOX-PROJECTED-MIPMAP-EDGE-LOD`](../../tests/runtime-workarounds/FIREFOX-PROJECTED-MIPMAP-EDGE-LOD/entry.md)
  (recorded after this run).

**NotSupported, with dEQP's reasons:** `texture` 113 (72 compressed
formats: "Compressed texture format not supported"; 41
"GL_OES_texture_half_float is not supported"); `fbo` 224 (90
"GL_EXT_texture_format_BGRA8888 is not supported"; 69
`completeness.attachment_combinations` as in slice 4a; 65 "Not supported",
every one a `depth_component16_stencil_index8` configuration, which the
driver reports `GL_FRAMEBUFFER_UNSUPPORTED` as WebGL 2 requires for
separate depth and stencil images); `clipping` 8 "Maximum line width is
too low for this test"; `rasterization` 9 "Support for line width 5 is
required"; `multisample` 16 "No multisample buffers" (the runner's
`ms0` config).

**Fixed during this run** (each its own commit, with native tests):

- `11cc97f5dd`: a deleted texture or renderbuffer stays in use while
  another framebuffer attaches it (ES 2.0.25 Appendix C.1.3). The driver
  had called that attachment dead and the framebuffer incomplete, so
  `fbo.render.recreate_*.no_rebind_*` (25) and
  `lifetime.attach.deleted_{input,output}.*` (4) got
  `GL_INVALID_FRAMEBUFFER_OPERATION`.
- `297b4beef7`: WebGL 2 always restarts primitives at the index type's
  largest value (WebGL 2.0 §5.18); GLES 2.0 draws it as a vertex. Indices
  that reach it are widened, so `buffer.write.use.index_array.*` (2) no
  longer lose line segments.
- `905af6254f`: differing stencil faces are drawn when only one face is
  used (points and lines, or culling on). dEQP's depth-stencil cases
  draw polygons with culling off, so their counts do not change.
- `61ffd61398` (Task 5 review): a reversed depth range is lowered only
  when nothing observes it, which turned the two `gl_DepthRange` cases'
  wrong images into the boundary's `GL_INVALID_OPERATION`.

A first Firefox pass at `24f60b6f0a` (before these) gave `shaders`
10,237 / 15 / 0 / 0 in 1,179 s, the same 15 cases.

Not run for this task: WebKit and Chromium over whole families, and the
legacy stack. Evidence: `.context/s4bt6-kgpu-cts/` of the producing
worktree holds `runs.sh`, `summarize.py`, `partial.py`,
`attribute_random.py`, the invariance reproduction with its verdicts, and
each family's `summary.json` and `cases.tsv` (`results/`).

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

- **WebKit `color_clear`.** Through slice 4b Task 6c, seven cases failed
  on WebKit only: the guest driver's `glClear` ran wrongly there after a
  long history, a confirmed JavaScriptCore defect
  ([`JSC-OMG-CCMP-DROPS-OR-OPERANDS`](../../tests/runtime-workarounds/JSC-OMG-CCMP-DROPS-OR-OPERANDS/entry.md)),
  with no workaround (above). In the Task 7 run (WebKit at `18bff107bb`)
  all 19 passed: that build did not hit the defect, and why was not
  examined. The defect is unchanged, so a later build can meet it again.
- **Stream retention is bounded by a submission throttle.** The driver
  keeps each submitted stream and upload staging copy until it retires. A
  flush that finds eight streams, or more than 16 MiB of staging, held
  waits for the newest held submission whose retirement brings both back
  under the limits (ruling F15);
  a context that is kept but never flushed again holds up to seven
  (`RECLAIM_AT - 1`) until a wait, a flush or its destroy. A context
  destroyed with unretired work is not leaked: it waits on the driver's
  retiring list until its work retires, then is freed and destroyed
  (ruling S13, [architecture](../architecture.md), command buffers).
- **The throttle's cost is unmeasured.** Past eight held streams each
  flush makes one blocking `kgpu wait`, on the newest held submission
  whose retirement brings both limits back under. It has not been
  benchmarked, so no performance claim is made.
- **`./run.sh test browser-memory`** was waived for slice 3 (Ruling R20),
  when no shipped image opened the kgpu device. Slice 6 moved the demos,
  and the gate now boots a kgpu display machine and passes on three
  engines ([architecture](../architecture.md), Known gaps, "Evidence not
  yet gathered").
- **Draw states WebGL 2 refuses are emulated (slice 4b).** A
  constant-color blend factor (`CONSTANT_COLOR`,
  `ONE_MINUS_CONSTANT_COLOR`) against a constant-alpha one
  (`CONSTANT_ALPHA`, `ONE_MINUS_CONSTANT_ALPHA`) as the source and
  destination RGB factors, which WebGL 1.0 §6.13 refuses, is drawn exactly
  (ruling F12): the source RGB factor is then a constant, so the emitted
  fragment shader writes `clamp(color, 0.0, 1.0)` times the driver's
  `_gBlendSrc` uniform holding it, and WebGL blends with `GL_ONE` for that
  factor. GLES 2.0's color buffers are fixed-point, so GL clamps before
  blending (§4.1.8) and the result is GL's. The uniform takes one fragment
  uniform vector, so `GL_MAX_FRAGMENT_UNIFORM_VECTORS` is 223. A reversed depth range
  (near past far, which WebGL 1.0 §6.12 refuses) is emulated exactly
  (ruling F11): WebGL gets the range ordered, the emitted vertex shader
  negates `gl_Position.z` under the driver's `_gDepth` uniform, and
  `gl_DepthRange` reads that uniform's GLES values
  ([architecture](../architecture.md)). The uniform takes one vertex
  uniform vector, so `GL_MAX_VERTEX_UNIFORM_VECTORS` is 255.
- **Two-sided stencil is drawn in two passes (ruling F10).** WebGL 1.0
  §6.10 takes one stencil reference and pair of masks for both faces.
  Points and lines use the front state only (§4.1.4), and with culling on
  only one face reaches the test (§3.5.1), so those draws are exact. A
  polygon draw whose faces differ in the stencil bits, with the test on and
  culling off, is drawn twice: back faces culled under the front face's
  reference and masks, then front faces culled under the back face's. Each
  polygon is tested once, with its own face's state. GL processes a draw's
  primitives in order, and the two passes draw every front-facing one
  before every back-facing one. The result differs only where the two
  overlap within one draw and their per-fragment operations do not
  commute: for example a back face's `GL_INCR` under a front face's
  `GL_REPLACE` (pinned by
  `two_stencil_passes_reorder_front_against_back_primitives`), or
  blending. Shadow volumes' `GL_INCR_WRAP` against `GL_DECR_WRAP`
  commute and are exact with depth writes off, as shadow volumes draw
  them; with depth writes on, a later primitive's depth test depends on
  the order.
- **Widened client indices are restaged on every draw.** WebGL 2 always
  restarts a primitive at the index type's largest value (WebGL 2.0
  §5.18), so a draw whose indices reach 255 (`GL_UNSIGNED_BYTE`) or 65535
  (`GL_UNSIGNED_SHORT`) has them widened to the next type. Since slice 4b
  Task 7, an element buffer read at an aligned offset keeps one widened
  copy, uploaded again only when its store changes. Client indices and
  unaligned offsets are still widened, staged and uploaded on every such
  draw. Widened indices past an executor buffer's 64 MiB are
  `GL_OUT_OF_MEMORY`. The cost is not measured.
- **A refusal is located only to its context run.** Since Slice 5 Task 3
  the executor drains WebGL's error flags once per context run, not after
  each draw and uniform upload, which took a uniform-and-draw pair from 12
  to 65 µs down to 0.6 to 1.4 µs. A refusal
  still faults only its own context, but the GPU worker's diagnostic names
  the run's seqno and command range rather than the call;
  `GpuWorkerInit.checkEachCall` restores per-call attribution for
  debugging ([architecture](../architecture.md), error checks).
- **The `performance` group's numbers are bounded by the throttle.**
  dEQP's performance measurer never waits for the GPU: it times the
  starts of successive `render()` calls, and a pbuffer's `postIterate` is
  only `glFlush` (Slice 5 Task 1, above). Since Slice 5 Task 2 the driver
  throttles each context to about eight submissions in flight (ruling
  F15), so the measured rate follows the GPU: `performance.blend` reports
  6 to 10 GPix/s on Chromium (Slice 5 Task 2, above). That is the rate of
  a queue eight submissions deep behind WebGL, not of a native driver.
  Slice 5 Task 11 reran `performance`'s five `#000` chunks on all three
  engines.
- **A WebGL context loss resets the device.** Since slice 5 Task 4 the
  kernel restarts it, at most three times in 60 s. Whether the later cases
  of a dEQP chunk that met a loss recover has not been run. dEQP-EGL's
  `robustness.reset_context` ran in slice 5 Task 11, but all 52 cases were
  NotSupported (they need an ES 3 window config), so no reset was
  provoked.
- **EGLImages of GL objects alias only what WebGL 2 can share (slice 5
  Task 12).** An image is the GPU worker's own object: a 2D texture's
  level, a cube map's face, or a renderbuffer; a color renderbuffer's
  storage moves into a texture of its format when the image is made.
  WebGL 2 has no texture views, so `glEGLImageTargetTexture2DOES` of a
  cube face, of a level above 0, or of a depth or stencil renderbuffer is
  `GL_INVALID_OPERATION`, as is `glEGLImageTargetRenderbufferStorageOES`
  of a luminance or alpha image (renderable at no attachment); each says
  why once per process. Renderbuffer siblings of cube faces and other
  levels work.
- **A GL-object EGLImage dies with the last context that holds it.**
  The executor names images per context (the export and import
  handshake that keeps processes apart), so once every context whose
  table holds an image is destroyed or lost, its storage is gone. If the
  driver already knows every holder is lost, a later sibling is
  `GL_INVALID_OPERATION` with a diagnostic. If the executor lost the
  exporting context first, the driver still exports from it, the import
  makes a dead image, and the new sibling gets zero storage with no GL
  error. Siblings that already exist keep their storage.
- **A faulted run's writes into a GL-object image are not zeroed.** Such
  an image has no BO, and no process reaches it without its owner's
  export (the guest driver exports only within its own process), so zero
  on fault (ruling G4) leaves it as the run left it.
- **A texture sibling of a mipmapped GL-object image source samples level
  0.** The sibling shares the source's WebGL texture, with its own sampler
  clamped to level of detail 0. ES gives the sibling the image's level 0
  alone, which a mipmapping filter finds incomplete (sampling (0, 0, 0, 1))
  unless the image is 1x1; WebGL 2 has no per-sampler base or maximum
  level, so while the source has a complete mip chain the sibling samples
  level 0 instead (slice 5 Task 12 review M2). Over a source with level 0
  alone, WebGL finds it incomplete just as ES does.
- **Re-specifying one image of a texture with several images moves the
  whole texture.** Each (face, level) of a texture may be the source of an
  image of its own, but WebGL 2 keeps one storage per texture: re-specifying
  one source image moves the texture to fresh storage with copies of its
  other images, so the texture stops sharing those other images' storage
  (their siblings keep it) and is no image's source after (slice 5 Task 12
  review M3).
- **Seamless cube filtering.** WebGL 2 filters cube maps across face
  edges (ES 3.0.6 §3.8.9.1) and cannot turn it off; GLES 2.0 filters each
  face alone. `LINEAR` cube sampling near a face edge differs (slice 4b
  Task 6, above).
- **The five Firefox gaps below** were recorded up to Firefox 159.0. Their
  standalone pages do not reproduce on Playwright Firefox 162.0, probably
  because Firefox 160 moved WebGL on macOS to Metal
  ([details](../browser-support.md#firefox-webgl-on-macos)). These suites
  have not been rerun on it.
- **Firefox ignores `invariant gl_Position`** on macOS with an Apple GPU
  (Firefox 155.0 and 159.0; confirmed,
  [`FIREFOX-INVARIANT-POSITION-IGNORED`](../../tests/runtime-workarounds/FIREFOX-INVARIANT-POSITION-IGNORED/entry.md)),
  with no workaround: 12 `functional.shaders.invariance` cases in each of
  dEQP-GLES2 and dEQP-GLES3, one shape reproduced standalone.
- **Firefox under-estimates projected mipmap level of detail** along the
  shared edge of a quad's two triangles, below the ES 3.0.6 §3.8.10.1
  lower bound, on macOS with an Apple GPU (Firefox 159.0; confirmed,
  [`FIREFOX-PROJECTED-MIPMAP-EDGE-LOD`](../../tests/runtime-workarounds/FIREFOX-PROJECTED-MIPMAP-EDGE-LOD/entry.md)),
  with no workaround: `texture.mipmap.*.projected`, 19 cases in
  dEQP-GLES3 and 9 in dEQP-GLES2.
- **Firefox ignores `SAMPLE_COVERAGE_INVERT`** (ES 3.0.6 §4.1.3) on macOS
  with an Apple GPU (Firefox 159.0; confirmed,
  [`FIREFOX-SAMPLE-COVERAGE-INVERT-IGNORED`](../../tests/runtime-workarounds/FIREFOX-SAMPLE-COVERAGE-INVERT-IGNORED/entry.md)),
  with no workaround: 4 `multisample.fbo_{4,max}_samples` cases.
- **Firefox drops one tangential component of a cube `textureGrad`
  gradient** per face on macOS with an Apple GPU (Firefox 159.0;
  confirmed,
  [`FIREFOX-CUBE-GRAD-COMPONENT-DROPPED`](../../tests/runtime-workarounds/FIREFOX-CUBE-GRAD-COMPONENT-DROPPED/entry.md)),
  with no workaround: 4 `shaders.texture_functions.texturegrad` cube
  cases.
- **Firefox's minifying `NEAREST` blits are not separable** (ES 3.0.6
  §4.3.3) on macOS with an Apple GPU (Firefox 159.0; confirmed,
  [`FIREFOX-BLIT-NEAREST-MIN-INCONSISTENT`](../../tests/runtime-workarounds/FIREFOX-BLIT-NEAREST-MIN-INCONSISTENT/entry.md)),
  with no workaround: 3 `fbo.blit.rect.nearest_consistency_min*` cases.
  The other 11 Firefox-only `fbo.blit` Fails are not reproduced
  standalone and remain suspected.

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
