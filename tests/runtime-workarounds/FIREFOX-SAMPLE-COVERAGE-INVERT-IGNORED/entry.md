# FIREFOX-SAMPLE-COVERAGE-INVERT-IGNORED

Status: confirmed on Playwright Firefox 159.0, macOS 27.2.1 on an Apple
M5 Max (WebGL renderer string "Apple M1, or similar"), at 4 samples and
at the RGBA8 maximum, 8. Not tested on a released Firefox, on Linux or
Windows, or on GPUs other than Apple silicon.
Firefox 162.0 does not show it (below).

## Defect

OpenGL ES 3.0.6 §4.1.3: with `SAMPLE_COVERAGE` enabled, the fragment's
coverage is ANDed with a temporary coverage generated from
`SAMPLE_COVERAGE_VALUE`, and "if `SAMPLE_COVERAGE_INVERT` is TRUE, the
temporary coverage is inverted (all bit values are inverted) before it is
ANDed with the fragment coverage." The mask for a given value and pixel is
fixed (the invariance requirement of the same section), so the masks for
`(v, FALSE)` and `(v, TRUE)` are complements. WebGL 2 inherits the rule
through `sampleCoverage(value, invert)`.

On the affected Firefox, `invert` has no effect for any value above 0:
`(v, TRUE)` covers the same samples as `(v, FALSE)`. Only `(0, TRUE)`
covers every sample. Non-inverted sample coverage is correct: it is
proportional to the value and invariant.

## Firefox 160 and later

The suite did not reproduce this on Playwright Firefox 162.0 (firefox-1586)
on 2027-01-01, macOS on an Apple M5 Max. The likely cause is Firefox's move
from Apple's OpenGL to Metal. [`FIREFOX-INVARIANT-POSITION-IGNORED`](../FIREFOX-INVARIANT-POSITION-IGNORED/entry.md#firefox-160-and-later)
says where Firefox still uses OpenGL, and which two runs would decide it.

## Why Kandelo is affected

The kgpu OpenGL ES driver hands the guest's `glSampleCoverage` state to
WebGL 2's `sampleCoverage`, so a guest's inverted coverage masks reach the
defect directly. In the OpenGL
ES 3.0 conformance run of 2026-12-10 and the regate at `57d496ced0` (see
[kgpu conformance](../../docs/graphics/kgpu-conformance.md)), dEQP-GLES3
`multisample.fbo_4_samples.{sample_coverage_invert,
proportionality_sample_coverage_inverted}` and
`multisample.fbo_max_samples.{sample_coverage_invert,
proportionality_sample_coverage_inverted}` fail on Firefox 159.0 only.
Kandelo reports 4 samples as the maximum, so `fbo_max_samples` also ran at
4; the page reproduces at both 4 and 8. A guest program that uses inverted
coverage to split a pixel's samples between two draws (dithered
transparency, stochastic blending) gets the same samples twice on Firefox.

## Workaround and its cost

None. No code in the tree works around this defect, so it has no tagged
sites; the documents that disclose it are listed in `sites_without_tags`.

A workaround would have to emulate sample coverage with `gl_SampleMask`,
which WebGL 2 (GLSL ES 3.00) does not have, or render each sample
separately. Neither is available or affordable.

## Evidence

**dEQP on the kgpu stack** (OpenGL ES 3.0 conformance run, 2026-12-09 and
2026-12-10, and the regate at `57d496ced0`): the 4 cases fail on Firefox
159.0 and pass on Chromium 159.0.8154.6 and WebKit 27.2.

**`repro/repro.html` through `driver.mjs`** (2026-12-10, 2 attempts each,
macOS 27.2.1 on an Apple M5 Max):

| Target | Version | Verdict | `sample_coverage_invert` differing pixels, 4 / 8 samples |
|---|---|---|---:|
| firefox (renderer "Apple M1, or similar") | 159.0 | reproduced 2 of 2 | 24,352 / 24,888 |
| chromium (`chromium` channel, ANGLE Metal) | 159.0.8154.6 | not-reproduced 2 of 2 | 0 / 0 |
| webkit (renderer "Apple GPU") | 27.2 | not-reproduced 2 of 2 | 0 / 0 |

The page mirrors dEQP's two cases (`es3fMultisampleTests.cpp`, VK-GL-CTS
`a119e62de3`): it renders into an RGBA8 multisample renderbuffer twice the
viewport size, resolves with `blitFramebuffer`, and reads the viewport,
placed as dEQP places it from a hash of the case name.

- `sample_coverage_invert`: with additive blending, 25 triangles of a fan
  drawn without a coverage mask must give the same image as the fan drawn
  with values i/24 and again with the same values inverted.
- `proportionality_sample_coverage_inverted`: 5·samples full-viewport red
  quads with value 1 - k/(n-1), inverted. The summed red must never
  decrease, the first image must be black and the last all red. On
  Firefox the first image (value 1.0, inverted) is already all red.
- A direct check: for each value, red with `(v, FALSE)` and then green
  with `(v, TRUE)` into black must give R + G = 255 at every pixel after
  resolve. On Firefox 256 to 1,024 of the 1,024 pixels fail for every
  value strictly between 0 and 1 (all of them at 0.25 and 0.5).

The fraction of samples each mask covers on its own, at 4 samples:

| v | Firefox `(v, FALSE)` | Firefox `(v, TRUE)` | Chromium and WebKit `(v, TRUE)` |
|---|---:|---:|---:|
| 0 | 0 | 1 | 1 |
| 0.25 | 0.25 | 0.25 | 0.75 |
| 0.5 | 0.5 | 0.5 | 0.5 |
| 1.0 | 1 | 1 | 0 |

At 0.5 the fractions agree on every engine; the direct check shows that
Firefox's two masks cover the same samples, where Chromium's and WebKit's
cover complementary ones. The 8-sample results are the same.

## Why this is not a Kandelo defect

The page is plain WebGL 2 with hand-written GLSL ES 3.00. It contains no
Kandelo code and needs no Kandelo build. §4.1.3 requires `(v, TRUE)` to
cover exactly the samples `(v, FALSE)` does not, and the page checks that
directly. Chromium and WebKit on the same machine pass every check from
the same page.

## Draft upstream report

Not filed. The maintainer is holding this draft for now (2026-12-10).

- **Title:** WebGL 2: `sampleCoverage(value, true)` ignores `invert` for
  value > 0 (macOS, Apple GPU)
- **Product / component:** Core / Graphics: CanvasWebGL
- **Summary:** With `SAMPLE_COVERAGE` enabled on a multisampled
  framebuffer, `sampleCoverage(v, true)` covers the same samples as
  `sampleCoverage(v, false)` for every v in (0, 1]; only v = 0 is
  inverted. OpenGL ES 3.0.6 §4.1.3 requires the inverted mask to be the
  complement. Seen at 4 and 8 samples. Chromium and WebKit on the same
  machine are correct.
- **Steps:** open `repro.html` from the attached `repro/` directory (any
  static server). It sets `window.__reproVerdict` and prints
  `reproduced` or `not-reproduced` with the per-check results and the
  fraction of samples each mask covers.
- **Expected:** `failed` is empty; `coveredInverted` is 1 −
  `coveredPlain` for each value.
- **Actual:** every check fails on Firefox 159.0, macOS 27.2.1;
  `coveredInverted` equals `coveredPlain` for every value above 0.

## Removal criteria

There is no workaround to remove. When a released Firefox
(`firefox-stable`) does not reproduce, record it, set the status to
`fixed-upstream`, and rerun

```
scripts/run-graphics-cts.sh gles3 firefox functional.multisample
```

Then say in `docs/graphics/kgpu-conformance.md` and `docs/browser-support.md`
which Firefox versions and Macs still have the gap. The entry is retired
when Kandelo supports none of them.
