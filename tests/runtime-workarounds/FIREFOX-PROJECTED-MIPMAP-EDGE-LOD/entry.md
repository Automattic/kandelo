# FIREFOX-PROJECTED-MIPMAP-EDGE-LOD

Status: confirmed on Playwright Firefox 159.0, macOS 27.2.1 on an Apple
M5 Max (WebGL renderer string "Apple M1, or similar"). Not tested on a
released Firefox, on Linux or Windows, or on GPUs other than Apple
silicon.
Firefox 162.0 does not show it (below).

## Defect

OpenGL ES 3.0.6 §3.8.10.1 defines the level of detail λ = log2 ρ from the
window-space derivatives of the perspective-correct texture coordinates.
An implementation may approximate ρ, but never below the largest scaled
partial derivative, max{|∂u/∂x|, |∂u/∂y|, |∂v/∂x|, |∂v/∂y|}. WebGL 2
inherits the rule.

On the affected Firefox, a quad drawn as two triangles under strong
perspective (its four vertices have different clip w) gets a λ below that
lower bound on the pixels along the edge the two triangles share. The
sampled mipmap level is then too detailed there: up to 0.66 levels below
the smallest λ dEQP accepts. Pixels away from the shared edge are
correct, and λ is never above the upper bound. The likely cause is that
2x2 quads straddling the edge take derivatives that do not extrapolate the
fragment's own triangle; the internal cause is not established.

The same effect appears with 2D, 3D and cube textures.

## Firefox 160 and later

The suite did not reproduce this on Playwright Firefox 162.0 (firefox-1586)
on 2027-01-01, macOS on an Apple M5 Max. The likely cause is Firefox's move
from Apple's OpenGL to Metal. [`FIREFOX-INVARIANT-POSITION-IGNORED`](../FIREFOX-INVARIANT-POSITION-IGNORED/entry.md#firefox-160-and-later)
says where Firefox still uses OpenGL, and which two runs would decide it.

## Why Kandelo is affected

The kgpu OpenGL ES driver draws a guest's textured triangles as WebGL 2
triangles with the guest's texture coordinates and clip w, so a guest's
perspective-projected mipmapped geometry meets the defect directly. In the
OpenGL ES 3.0 conformance run of 2026-12-10 and the regate at
`57d496ced0` (see [kgpu conformance](../../docs/graphics/kgpu-conformance.md)),
these cases fail on Firefox 159.0 only:

- dEQP-GLES3 `texture.mipmap.2d.projected.{linear_linear_clamp,
  linear_linear_repeat, linear_nearest_mirror, linear_nearest_repeat,
  nearest_linear_clamp, nearest_linear_repeat, nearest_nearest_mirror}`
  (7), `texture.mipmap.3d.projected.{linear_linear_mirror,
  linear_linear_repeat, linear_nearest_clamp, linear_nearest_mirror,
  linear_nearest_repeat, nearest_linear_mirror, nearest_linear_repeat,
  nearest_nearest_clamp}` (8) and `texture.mipmap.cube.projected.*` (4);
- dEQP-GLES2 `texture.mipmap.2d.projected` (the same 7) and
  `texture.mipmap.cube.projected.{nearest_linear, nearest_nearest}`.

dEQP-GLES2 `texture.mipmap.cube.projected.{linear_linear, linear_nearest}`
fail on every engine instead, from the seamless cube filtering boundary
(WebGL 2 is always seamless), and are not counted here. dEQP picks the
viewport position from a hash of the case name, which is why only some
wrap modes of each filter fail.

The standalone page reproduces the 2D cases for all four filters, the 3D
cases for the two `*_MIPMAP_LINEAR` filters and the cube case for
`NEAREST_MIPMAP_LINEAR`. The other failing cases (3D with
`*_MIPMAP_NEAREST`, and cube with the other filters) are attributed to this
defect because they fail the same way, on Firefox only, and pass on
Chromium and WebKit with the same `deqp-gles3.wasm` and `deqp-gles2.wasm`.
A guest program that draws perspective-projected mipmapped surfaces sees
over-sharp, aliased texels along the diagonal of each quad on Firefox.

## Workaround and its cost

None. No code in the tree works around this defect, so it has no tagged
sites; the documents that disclose it are listed in `sites_without_tags`.

A workaround would have to compute λ itself and sample with explicit
gradients or an explicit level, in every fragment shader that samples a
mipmapped texture. That costs shader code and performance on every engine
and changes the filtering every engine produces.

## Evidence

**dEQP on the kgpu stack** (OpenGL ES 3.0 conformance run, 2026-12-09 and
2026-12-10, and the regate at `57d496ced0`): the cases above fail on
Firefox 159.0 and pass on Chromium 159.0.8154.6 and WebKit 27.2. Earlier
GLES2 runs on Firefox 155.0 recorded the same family as a suspected
defect (7 cases in slice 4b, more as later runs added cases).

**`repro/repro.html` through `driver.mjs`** (2026-12-10, 2 attempts each,
macOS 27.2.1 on an Apple M5 Max):

| Target | Version | Verdict | Failing pixels | On the shared edge |
|---|---|---|---:|---:|
| firefox (renderer "Apple M1, or similar") | 159.0 | reproduced 2 of 2 | 226 | 226 |
| chromium (`chromium` channel, ANGLE Metal) | 159.0.8154.6 | not-reproduced 2 of 2 | 0 | 0 |
| webkit (renderer "Apple GPU") | 27.2 | not-reproduced 2 of 2 | 0 | 0 |

The page draws dEQP's grids (4x4 cells of 64x64 for 2D, 32x32 for 3D,
dEQP's `randomPartition` of a 128x128 viewport for cube) with each of the
four `*_MIPMAP_*` min filters at the four parities of the viewport origin.
Every mipmap level is one solid color, so a pixel's color also gives the λ
the engine used. On Firefox 159.0:

- 2D fails all four filters at origin parities (0,0) and (1,1), 11 to 31
  pixels per run; parities (1,0) and (0,1) are clean.
- 3D fails `NEAREST_MIPMAP_LINEAR` and `LINEAR_MIPMAP_LINEAR` at (0,0) and
  (1,1), 11 to 13 pixels.
- Cube fails `NEAREST_MIPMAP_LINEAR`, 1 to 3 pixels at each parity.

Every failing pixel is within one pixel of the quad's diagonal. The λ
Firefox used is 0.11 to 0.66 below dEQP's lower bound (the worst pixel per
cell); for example a 2D pixel sampled level 1 where the bounds were [1.59,
5.95]. No pixel exceeds the upper bound.

The verifier is a port of dEQP's (`gluTextureTestUtil`
`computeTextureLookupDiff`, `tcuTexLookupVerifier`, VK-GL-CTS
`a119e62de3`). It takes exact projected derivatives at the pixel and its 4
neighbours (8 for cube), widens the bounds by `derivateBits` 10 and
`lodBits` 6 (3 for cube), allows ρ anywhere in [max |d|, √2·Σ|d|] per
axis, and accepts any color the filter can produce for a λ inside the
bounds. A first version used the specification's own upper bound
(mu + mv) instead of dEQP's √2·Σ. It flagged one cell on all three
engines, where every engine samples λ ≈ 1.5 against an exact λ of about
1.03; dEQP's wider bound accepts that, and the page uses dEQP's bound.

Simplification: for cube `LINEAR_MIPMAP_*` filters, pixels whose footprint
could cross a face edge are skipped, because seamless filtering blends
faces there; for `NEAREST_MIPMAP_*` only pixels within 1% of a face edge
are skipped. The page reports the skipped count.

## Why this is not a Kandelo defect

The page is plain WebGL 2 with hand-written GLSL ES 3.00. It contains no
Kandelo code and needs no Kandelo build. Its lower bound is already the
minimum of max |d| over the pixel and its neighbours, minus dEQP's
precision allowance, so it covers the one-pixel offsets that 2x2 finite
differences introduce. A λ below it is outside the latitude §3.8.10.1
gives an approximation of ρ; this also answers the earlier open question
whether Firefox's approximation might be one the specification permits.
Chromium and WebKit on the same machine produce no failing pixel from the
same page.

## Draft upstream report

Not filed. The maintainer is holding this draft for now (2026-12-10).

- **Title:** WebGL 2: mipmap level of detail too low along the shared edge
  of a perspective-projected quad (macOS, Apple GPU)
- **Product / component:** Core / Graphics: CanvasWebGL
- **Summary:** A quad drawn as two triangles whose vertices have
  different clip w samples a mipmap level that is too detailed on the
  pixels along the triangles' shared edge. The implied λ is up to 0.66
  below max{|∂u/∂x|, |∂u/∂y|, |∂v/∂x|, |∂v/∂y|}, the lower bound OpenGL ES
  3.0.6 §3.8.10.1 places on any approximation of ρ. 2D, 3D and cube
  textures are affected. Chromium and WebKit on the same machine are
  correct.
- **Steps:** open `repro.html` from the attached `repro/` directory (any
  static server). It sets `window.__reproVerdict` and prints
  `reproduced` or `not-reproduced` with each failing pixel's implied λ,
  the bounds, and its distance from the quad diagonal.
- **Expected:** `failed` is empty.
- **Actual:** 226 failing pixels on Firefox 159.0, macOS 27.2.1, all
  within one pixel of the diagonal. Chromium 159 and WebKit 27.2 give 0.

## Removal criteria

There is no workaround to remove. When a released Firefox
(`firefox-stable`) does not reproduce, record it, set the status to
`fixed-upstream`, and rerun

```
scripts/run-graphics-cts.sh gles3 firefox functional.texture.mipmap
```

Run both `gles2` and `gles3`.
Then say in `docs/graphics/kgpu-conformance.md` and `docs/browser-support.md`
which Firefox versions and Macs still have the gap. The entry is retired
when Kandelo supports none of them.
