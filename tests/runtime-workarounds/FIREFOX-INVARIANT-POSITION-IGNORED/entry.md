# FIREFOX-INVARIANT-POSITION-IGNORED

Status: confirmed on Playwright Firefox 155.0 and 159.0, macOS 27.2.1 on
arm64 (WebGL renderer string "Apple M1, or similar"; the 159.0 run was on
an Apple M5 Max). Not tested on a released Firefox, on Linux or Windows,
or on GPUs other than Apple silicon.
Firefox 162.0 does not show it (below).

## Defect

GLSL ES 3.00.6 §4.6.1: when two vertex shaders both declare
`invariant gl_Position` and compute it with the same expression from the
same inputs, it must have the same value in both, whatever else either
shader computes ("the values output by the shader ... will be identical
for programs which compute it with the same code from the same inputs").
WebGL 2 inherits the rule.

On the affected Firefox, a vertex shader that also writes an unrelated
output built from the same subexpressions as `gl_Position` gives a
different `gl_Position` than a shader that does not. Under a depth
`EQUAL` test the second shader's fragments then fail where the first
shader's passed. The standalone page reproduces one shape: dEQP's
`invariance.highp.common_subexpression_1`, two shaders sharing the
subexpressions `1e20 * a_input.zzxx` and a product of `1e9`/`1e-9`
factors.

## Firefox 160 and later

The suite did not reproduce this on Playwright Firefox 162.0 (firefox-1586)
on 2027-01-01, macOS on an Apple M5 Max. Five other Firefox WebGL defects
disappeared in the same run. The likely cause is that Firefox 160 draws WebGL
on macOS with ANGLE on Metal instead of Apple's OpenGL
([bug 2079810](https://bugzilla.mozilla.org/show_bug.cgi?id=2079810)). That
would leave the defect in place wherever Firefox still uses OpenGL:

- Firefox before 160, which includes ESR 153;
- macOS before 12 and Macs with more than one GPU
  ([bug 2053067](https://bugzilla.mozilla.org/show_bug.cgi?id=2053067)), and
  from Firefox 161 on Macs with an NVIDIA GPU
  ([bug 2092355](https://bugzilla.mozilla.org/show_bug.cgi?id=2092355));
- a profile with `webgl.disable-angle` set to true.

None of these was run. Two runs would decide it: this page on released
Firefox 162, and on Firefox 162 with `webgl.disable-angle=true`, which should
reproduce it again. The suite's record does not name the renderer.

## Why Kandelo is affected

The kgpu OpenGL ES driver's GLSL emitter (`kandelo-glsl`) writes
`invariant gl_Position;` for a GLSL ES 1.00 vertex shader that declares it,
and emits the shader's expression unchanged. dEQP-GLES2 on the kgpu stack
then fails 12 cases on Firefox only:
`shaders.invariance.{highp,mediump}.{common_subexpression_1,
common_subexpression_2, common_subexpression_3, loop_4}` and
`shaders.invariance.lowp.{common_subexpression_1, common_subexpression_2,
common_subexpression_3, loop_1}` (see
[kgpu conformance](../../docs/graphics/kgpu-conformance.md)). Only the
`common_subexpression_1` shape is reproduced standalone. The other 11 are
attributed to this defect because they fail the same way, on Firefox only,
from the same emitted declaration, and pass on Chromium and WebKit with the
same `deqp-gles2.wasm`. dEQP-GLES3 fails the same 12 cases of
`shaders.invariance`, on Firefox 159.0 only, in the OpenGL ES 3.0
conformance run of 2026-12-10. `kandelo-glsl` emits every shader as
`#version 300 es`, so a guest's GLSL ES 1.00 shader also reaches Firefox
as ES 3.00. A standalone port of all of dEQP's invariance shader pairs
(not kept in this directory) fails exactly these 12 as ES 3.00 shaders on
Firefox 159.0, and passes all of them written as ES 1.00. A guest
program that relies on invariance for
multi-pass rendering (a depth pre-pass followed by `GL_EQUAL`, decals)
sees z-fighting gaps on Firefox.

## Workaround and its cost

None. No code in the tree works around this defect, so it has no tagged
sites; the documents that disclose it are listed in `sites_without_tags`.
Firefox stays at 12 failures in `functional.shaders.invariance`.

A workaround would have to keep Firefox's shader compiler from
reassociating or sharing the position's subexpressions with other outputs,
for example by computing `gl_Position` in a separate function the compiler
must not inline, or by emitting the shader twice. Neither is known to work
in the affected pipeline (Firefox's shader translator, then the compiler of
Apple's OpenGL), and each costs code and performance in every vertex shader on every engine.

## Evidence

**dEQP on the kgpu stack** (slice 4b Task 6, 2026-11-28): the 12 cases fail
on Firefox 155.0 and pass on Chromium 153.0.8010.12 and WebKit 26.6, all
from the same `deqp-gles2.wasm` and stream. The emitted vertex shaders of
both programs of each case were read: each declares `invariant
gl_Position;` and computes `gl_Position` with the same expression text.

**`repro/repro.html` through `driver.mjs`** (2026-11-29, 2 attempts each,
macOS 27.2.1 arm64):

| Target | Version | Verdict | Control red | Test red |
|---|---|---|---:|---:|
| firefox (renderer "Apple M1, or similar") | 155.0 | reproduced 2 of 2 | 0 | 4,646 |
| chromium (`chromium` channel) | 153.0.8010.12 | not-reproduced 2 of 2 | 0 | 0 |
| webkit | 26.6 | not-reproduced 2 of 2 | 0 | 0 |

The first run, on 2026-11-28, gave the same counts.

On 2026-12-10, `runtime-workarounds run --id
FIREFOX-INVARIANT-POSITION-IGNORED` on Firefox 159.0 and the driver on
the controls, 2 attempts each, macOS 27.2.1 on an Apple M5 Max:

| Target | Version | Verdict | Control red | Test red |
|---|---|---|---:|---:|
| firefox (renderer "Apple M1, or similar") | 159.0 | reproduced 2 of 2 | 0 | 4,646 |
| chromium (`chromium` channel) | 159.0.8154.6 | not-reproduced 2 of 2 | 0 | 0 |
| webkit | 27.2 | not-reproduced 2 of 2 | 0 | 0 |

"Red" is the number of
pixels of the 256x256 canvas where the first shader's red was not covered
by the second shader's green; the control draws shader B twice from two
programs of identical text.

## Why this is not a Kandelo defect

The page is plain WebGL 2 with hand-written GLSL ES 3.00. It contains no
Kandelo code and needs no Kandelo build. Both programs declare
`invariant gl_Position` and compute `gl_Position = a_input + fract(c) + e`
from the same attribute and the same subexpression text, so §4.6.1 requires
identical results. The control (B against B) is never variant, which shows
the depth `EQUAL` comparison itself is exact, and Chromium and WebKit
produce zero variant pixels from the same page.

## Draft upstream report

Not filed. The maintainer is holding this draft for now (2026-11-29).

- **Title:** WebGL 2: `invariant gl_Position` not honored when another
  output shares subexpressions (macOS, Apple GPU)
- **Product / component:** Core / Graphics: CanvasWebGL
- **Summary:** Two vertex shaders that both declare `invariant gl_Position`
  and compute it from the same expression produce different window z on
  macOS (Apple M1). Shader A also writes an unrelated output built from the
  same subexpressions; shader B does not. Drawing the same triangles with A
  (depth `ALWAYS`) and then B (depth `EQUAL`) leaves about 4,600 of 65,536
  pixels where B's depth differed. GLSL ES 3.00.6 §4.6.1 requires the
  values to be identical.
- **Steps:** open `repro.html` from the attached `repro/` directory (any
  static server). It sets `window.__reproVerdict` and prints
  `reproduced` or `not-reproduced` with the variant-pixel counts.
- **Expected:** `test.red` is 0, as `control.red` is.
- **Actual:** `test.red` is 4,646 on Firefox 155.0, macOS 27.2.1, Apple
  M1. Chromium 153 and WebKit 26.6 give 0 on the same machine.

## Removal criteria

There is no workaround to remove. When a released Firefox
(`firefox-stable`) does not reproduce, record it, set the status to
`fixed-upstream`, and rerun

```
scripts/run-graphics-cts.sh gles2 firefox functional.shaders.invariance
```

Run both `gles2` and `gles3`.
Then say in `docs/graphics/kgpu-conformance.md` and `docs/browser-support.md`
which Firefox versions and Macs still have the gap. The entry is retired
when Kandelo supports none of them.
