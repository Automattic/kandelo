# FIREFOX-BLIT-NEAREST-MIN-INCONSISTENT

Status: confirmed on Playwright Firefox 159.0, macOS 27.2.1 on an Apple
M5 Max (WebGL renderer string "Apple M1, or similar"), for three
minifying `NEAREST` blits. Not tested on a released Firefox, on Linux or
Windows, or on GPUs other than Apple silicon.
Firefox 162.0 does not show it (below).

## Defect

OpenGL ES 3.0.6 §4.3.3: `blitFramebuffer` with `NEAREST` maps each
destination pixel's center into the source rectangle, scaling x and y
independently, and copies the texel that contains the mapped point. The
mapping is separable, so a destination pixel's source column depends only
on its x and its source row only on its y. Blitting a source made of
uniform cells of two colors must therefore give a grid: every pixel one of
the two colors, decided by its column and its row alone. WebGL 2 inherits
the rule.

On the affected Firefox, three minifying blits of such a grid (source
rectangle larger than the destination) leave 17 pixels each that break
the grid: a pixel gets the other color than its row and column call for.
The 17 pixels are two column segments of the destination rectangle
(20,20)-(71,80): x = 30 for rows 68 to 79 and x = 24 for rows 75 to 79.
Each segment starts at the rectangle's diagonal from (20,80) to (71,20)
and runs to its top edge, so in the part of the rectangle on one side of
that diagonal, those two columns copy a different source column than in
the rest. That suggests the blit is drawn as two triangles whose
interpolated source coordinate rounds differently in each; the internal
cause is not established. Magnifying blits and the other minifying
orientations are consistent.

## Firefox 160 and later

The suite did not reproduce this on Playwright Firefox 162.0 (firefox-1586)
on 2027-01-01, macOS on an Apple M5 Max. The likely cause is Firefox's move
from Apple's OpenGL to Metal. [`FIREFOX-INVARIANT-POSITION-IGNORED`](../FIREFOX-INVARIANT-POSITION-IGNORED/entry.md#firefox-160-and-later)
says where Firefox still uses OpenGL, and which two runs would decide it.

## Why Kandelo is affected

The kgpu OpenGL ES driver executes a guest's `glBlitFramebuffer` as a
WebGL 2 `blitFramebuffer` with the guest's rectangles and filter, so a
guest's minifying `NEAREST` blits reach the defect directly. In the OpenGL
ES 3.0 conformance run of 2026-12-10 and the regate at `57d496ced0` (see
[kgpu conformance](../../docs/graphics/kgpu-conformance.md)), dEQP-GLES3
`fbo.blit.rect.nearest_consistency_{min, min_reverse_src_dst_x,
min_reverse_src_dst_y}` fail on Firefox 159.0 only. This entry covers
those three cases.

Firefox also fails, only there, other `fbo.blit` cases that are **not**
reproduced standalone and stay suspected: `fbo.blit.rect.nearest_consistency_{mag,
mag_reverse_src_dst_x, mag_reverse_src_dst_y}` (the page's magnifying
variants are consistent on Firefox), the 7
`fbo.blit.rect.out_of_bounds*_linear` cases, and
`fbo.blit.default_framebuffer.srgb8_alpha8_linear_out_of_bounds_blit_to_default`.
They are not attributed to this entry. A guest program that downsamples
with `NEAREST` blits sees short runs of wrong pixels in a few columns of
the destination on Firefox.

## Workaround and its cost

None. No code in the tree works around this defect, so it has no tagged
sites; the documents that disclose it are listed in `sites_without_tags`.

A workaround would replace minifying `NEAREST` blits with a textured draw
that computes each pixel's source texel itself. That costs a shader, a
texture view of the read buffer, and state save and restore around every
such blit, on every engine.

## Evidence

**dEQP on the kgpu stack** (OpenGL ES 3.0 conformance run, 2026-12-09 and
2026-12-10, and the regate at `57d496ced0`): the 3 cases fail on Firefox
159.0 and pass on Chromium 159.0.8154.6 and WebKit 27.2.

**`repro/repro.html` through `driver.mjs`** (2026-12-10, 2 attempts each,
macOS 27.2.1 on an Apple M5 Max):

| Target | Version | Verdict | Variants failing (of 14) | Inconsistent pixels per failing variant |
|---|---|---|---:|---:|
| firefox (renderer "Apple M1, or similar") | 159.0 | reproduced 2 of 2 | 3 | 17 |
| chromium (`chromium` channel) | 159.0.8154.6 | not-reproduced 2 of 2 | 0 | 0 |
| webkit | 27.2 | not-reproduced 2 of 2 | 0 | 0 |

The page mirrors dEQP's `nearest_consistency_*` cases. It draws a
127x119 RGBA8 source of 8x8 cells in two colors (through a `NEAREST`
texture, as dEQP does), blits it with `NEAREST` into a 132x128 RGBA8
destination cleared to blue, reads the destination back, and checks every
pixel of the destination rectangle against the grid its first row and
first column define. It runs both of dEQP's rectangle pairs, magnifying
(source (20,10)-(74,88) to (10,10)-(91,101)) and minifying ((10,20)-(78,100)
to (20,20)-(71,80)), each in the 7 orientations: as given, and with the
source, the destination, or both reversed in x or in y. On Firefox the
failing variants are `min`, `min_reverse_src_dst_x` and
`min_reverse_src_dst_y`, 17 inconsistent pixels each and no pixel of a
third color; the first is (30,68), which got the second color where the
grid needs the first. The 7 magnifying variants and the 4 other minifying
ones are consistent. The page had the same results on 2026-12-09. A
throwaway copy of the page that lists every inconsistent pixel (not kept
here) gave the same 17 in each failing variant: (30,68) to (30,79) and
(24,75) to (24,79).

## Why this is not a Kandelo defect

The page is plain WebGL 2 with one hand-written GLSL ES 3.00 program
used only to fill the source. It contains no Kandelo code and needs no
Kandelo build. A `NEAREST` blit is separable by definition, so no
implementation choice of rounding at texel edges can produce a pixel whose
color is not the one its row and its column call for. Chromium and WebKit on the
same machine produce a consistent grid in all 14 variants from the same
page.

## Draft upstream report

Not filed. The maintainer is holding this draft for now (2026-12-10).

- **Title:** WebGL 2: minifying `blitFramebuffer` with `NEAREST` is not
  separable (macOS, Apple GPU)
- **Product / component:** Core / Graphics: CanvasWebGL
- **Summary:** Blitting a grid of uniform two-color cells from
  (10,20)-(78,100) to (20,20)-(71,80) with `NEAREST` leaves 17 pixels
  whose color is not the one their row and column call for: columns 30
  (rows 68 to 79) and 24 (rows 75 to 79), each from the destination
  rectangle's diagonal to its top edge. OpenGL ES 3.0.6 §4.3.3 maps x and
  y independently, so the result must be a grid. The same rectangles with
  source and destination both reversed in x, or both in y, fail the same
  way. Chromium and WebKit on the same machine are correct.
- **Steps:** open `repro.html` from the attached `repro/` directory (any
  static server). It sets `window.__reproVerdict` and prints
  `reproduced` or `not-reproduced` with each variant's inconsistent-pixel
  count and its first bad pixel.
- **Expected:** `failed` is empty.
- **Actual:** `min`, `min_reverse_src_dst_x` and `min_reverse_src_dst_y`
  fail with 17 inconsistent pixels each on Firefox 159.0, macOS 27.2.1.

## Removal criteria

There is no workaround to remove. When a released Firefox
(`firefox-stable`) does not reproduce, record it, set the status to
`fixed-upstream`, and rerun

```
scripts/run-graphics-cts.sh gles3 firefox functional.fbo.blit
```

Then say in `docs/graphics/kgpu-conformance.md` and `docs/browser-support.md`
which Firefox versions and Macs still have the gap. The entry is retired
when Kandelo supports none of them.
