# FIREFOX-CUBE-GRAD-COMPONENT-DROPPED

Status: confirmed on Playwright Firefox 159.0, macOS 27.2.1 on an Apple
M5 Max (WebGL renderer string "Apple M1, or similar"), in the fragment and
the vertex stage. Not tested on a released Firefox, on Linux or Windows,
or on GPUs other than Apple silicon.
Firefox 162.0 does not show it (below).

## Defect

GLSL ES 3.00.6 §8.8: `textureGrad(samplerCube P, dPdx, dPdy)` takes the
derivatives of `P` "in the coordinate system used before texture
coordinates are projected onto the appropriate cube face". OpenGL ES 3.0.6
§3.8.10 (equation 3.20) maps `P` to face coordinates s = (sc/|ma| + 1)/2,
t = (tc/|ma| + 1)/2, and §3.8.10.1 takes λ = log2 ρ from the derivatives
of u = size·s, v = size·t. When `P` lies inside a face and only one
tangential component of `dPdx` or `dPdy` is non-zero, ∂ma = 0 and the
chain rule gives a single non-zero derivative, ∂u = size·d/(2|ma|). Every
approximation of ρ that §3.8.10.1 permits (max ≤ ρ ≤ sum) then equals it,
so λ is fixed up to precision.

On the affected Firefox, one of the two tangential components of an
explicit cube gradient is ignored on every face: the component whose axis
is (major axis + 1) mod 3, that is y on the ±X faces, z on the ±Y faces
and x on the ±Z faces. A gradient along only that axis gives λ = 0, and
the most detailed level is sampled whatever the gradient's size. The other
tangential axis gives the correct λ. Both stages, and `dPdx` and `dPdy`,
behave the same; 2D `textureGrad` is correct.

## Firefox 160 and later

The suite did not reproduce this on Playwright Firefox 162.0 (firefox-1586)
on 2027-01-01, macOS on an Apple M5 Max. The likely cause is Firefox's move
from Apple's OpenGL to Metal. [`FIREFOX-INVARIANT-POSITION-IGNORED`](../FIREFOX-INVARIANT-POSITION-IGNORED/entry.md#firefox-160-and-later)
says where Firefox still uses OpenGL, and which two runs would decide it.

## Why Kandelo is affected

The kgpu OpenGL ES driver emits a guest's `textureGrad` on a cube sampler
unchanged in its GLSL ES 3.00 output (`kandelo-glsl`), so the guest's
gradients reach the defect directly. In the OpenGL ES 3.0 conformance run
of 2026-12-09 and 2026-12-10 (see
[kgpu conformance](../../docs/graphics/kgpu-conformance.md)), dEQP-GLES3
`shaders.texture_functions.texturegrad.{samplercube_fixed,isamplercube}_{fragment,vertex}`
(4) fail on Firefox 159.0 only. Those cases sample the +Z face at
|ma| = 1.01 with only `dPdx.x` or only `dPdy.x` non-zero: the dropped
component on that face. The −Z cases with a `.y` gradient pass on
Firefox, as this defect predicts. The regate at `57d496ced0` did not
select any `texturegrad` case. An earlier OpenGL ES 3.0 gate (step 4f,
2026-12-09) recorded the same four failures on Firefox only, so they are
not intermittent. A guest program that
samples a cube map with explicit gradients (environment maps with
anisotropy or derivative control) gets aliased, over-sharp lookups on
Firefox for part of each face's directions.

## Workaround and its cost

None. No code in the tree works around this defect, so it has no tagged
sites; the documents that disclose it are listed in `sites_without_tags`.

A workaround would compute λ from the cube gradients in the shader and
call `textureLod`, which loses the engine's anisotropic filtering and
costs instructions in every cube `textureGrad` on every engine.

## Evidence

**dEQP on the kgpu stack** (OpenGL ES 3.0 conformance run, 2026-12-09
and 2026-12-10): the 4 cases fail on Firefox 159.0 and pass on Chromium
159.0.8154.6 and WebKit 27.2.

**`repro/repro.html` through `driver.mjs`** (2026-12-10, 2 attempts each,
macOS 27.2.1 on an Apple M5 Max):

| Target | Version | Verdict | Judged series failing (of 40) | ±Y series deviating (of 16, not judged) |
|---|---|---|---:|---:|
| firefox (renderer "Apple M1, or similar") | 159.0 | reproduced 2 of 2 | 16 | 8 |
| chromium (`chromium` channel, ANGLE Metal) | 159.0.8154.6 | not-reproduced 2 of 2 | 0 | 16 |
| webkit (renderer "Apple GPU") | 27.2 | not-reproduced 2 of 2 | 0 | 0 |

The page samples a 256² RGBA8 cube with 9 levels. Each level is one solid
color, the same on all six faces, with `LINEAR_MIPMAP_LINEAR`, so a
pixel's red channel gives λ (red = 30·λ). Each pixel of a 128x112 image
calls `textureGrad` at |ma| = 1.01 with exactly one non-zero tangential
gradient component, d = 0.2·(x + 0.5)/128, so the exact λ rises from 0
(clamped) to 4.66 across the image. A series is one stage (fragment, or
vertex with one `POINTS` vertex per pixel), one face, one tangent axis,
and `dPdx` or `dPdy`; a pixel fails when its λ is more than 0.25 from the
exact value. The judged series are the 32 on the ±X and ±Z faces and 8 2D
`textureGrad` series, the control.

On Firefox, each failing series fails 13,664 of 14,336 pixels: λ = 0
across the whole ramp (the remaining pixels are those whose exact λ is
within the tolerance of 0). The failing series are exactly the dropped
axis on each face, in both stages and for `dPdx` and `dPdy`. The other
axis, and every 2D series, are within 0.02 of the exact λ.

The ±Y faces are reported in `yFaces` and excluded from the verdict. On
Firefox they show the same dropped component (z, 8 series). They are
excluded because Chromium deviates there too; see below.

### Separate observation: Chromium on the ±Y faces

This observation is not part of the Firefox verdict and is not reduced.
On Chromium 159.0.8154.6 (ANGLE Metal, Apple M5 Max), on the ±Y faces
only, a gradient along x gives λ about 0.5 above the exact value (13,888
of 14,336 pixels off by more than 0.25), and a gradient along z gives
λ = 0 (13,664 pixels), in both stages. The ±X and ±Z faces are exact on
Chromium. WebKit 27.2 on the same GPU is exact on all six faces, so the
Apple GPU's own cube gradient handling is not the cause. dEQP's
`texturegrad` cube cases use only the ±Z faces, so Chromium passes them,
and no Kandelo test or document depends on this observation. It needs its
own reduction before anyone calls it a Chromium defect.

## Why this is not a Kandelo defect

The page is plain WebGL 2 with hand-written GLSL ES 3.00. It contains no
Kandelo code and needs no Kandelo build. With a single non-zero gradient
component λ has no implementation latitude, the 2D control on the same
page is correct, the other tangential axis of the same face is correct,
and WebKit on the same machine is exact on every face and series.

## Draft upstream report

Not filed. The maintainer is holding this draft for now (2026-12-10).

- **Title:** WebGL 2: cube-map `textureGrad` ignores one tangential
  gradient component per face (macOS, Apple GPU)
- **Product / component:** Core / Graphics: CanvasWebGL
- **Summary:** `textureGrad` on a `samplerCube` ignores the gradient
  component along axis (major axis + 1) mod 3: y on ±X, z on ±Y, x on ±Z.
  A gradient along only that axis gives λ = 0, so the base level is
  sampled at any gradient size; the other tangential axis is correct. GLSL
  ES 3.00.6 §8.8 and OpenGL ES 3.0.6 §3.8.10 fix λ at log2(size·d/(2|ma|))
  for such a gradient. Seen in the fragment and vertex stages. WebKit on
  the same machine is exact.
- **Steps:** open `repro.html` from the attached `repro/` directory (any
  static server). It sets `window.__reproVerdict` and prints
  `reproduced` or `not-reproduced` with each failing series, its worst
  pixel's implied and exact λ, and a ramp of samples.
- **Expected:** `failed` is empty.
- **Actual:** 16 series fail on Firefox 159.0, macOS 27.2.1, with λ = 0
  where the exact λ is up to 4.66.

## Removal criteria

There is no workaround to remove. When a released Firefox
(`firefox-stable`) does not reproduce, record it, set the status to
`fixed-upstream`, and rerun

```
scripts/run-graphics-cts.sh gles3 firefox functional.shaders.texture_functions.texturegrad
```

Then say in `docs/graphics/kgpu-conformance.md` and `docs/browser-support.md`
which Firefox versions and Macs still have the gap. The entry is retired
when Kandelo supports none of them.
