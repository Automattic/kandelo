# FIREFOX-SHORT-UBYTE-DRAW-RESTART

Status: confirmed on Playwright Firefox 159.0, macOS. Firefox 162.0 does not
show it (below). Not filed upstream.

## Defect

WebGL 2 always restarts a strip or loop at the largest value of the index
type (WebGL 2.0, "Primitive Restart is Always Enabled"): 0xFF for
`UNSIGNED_BYTE` indices. After one `drawElements` with `UNSIGNED_BYTE`
indices whose count is above 0 but too few for one primitive (1 or 2 for
the triangle modes, 1 for `LINES` and `LINE_STRIP`), later `UNSIGNED_BYTE`
draws from the same buffer no longer restart at 0xFF: they draw the extra
primitives that joining across the restart index makes. A draw too short
for one primitive draws nothing (OpenGL ES 3.0.6 §2.6.1) and must change
no state. `UNSIGNED_SHORT` indices are unaffected, as are counts of 0,
`POINTS`, and counts of at least one primitive.

## Firefox 160 and later

The suite did not reproduce this on Playwright Firefox 162.0 (firefox-1586)
on 2027-01-01, macOS on an Apple M5 Max. The likely cause is Firefox's move
from Apple's OpenGL to Metal. [`FIREFOX-INVARIANT-POSITION-IGNORED`](../FIREFOX-INVARIANT-POSITION-IGNORED/entry.md#firefox-160-and-later)
says where Firefox still uses OpenGL, and which two runs would decide it.

## Why Kandelo is affected

The guest driver sent every draw with a count above 0 to the executor,
which issued it to WebGL. dEQP-GLES3 `functional.primitive_restart.*.
unsigned_byte` cases draw their reference image piece by piece, including
one- and two-index pieces, so the next case's restart draw lost its
restarts: 78 of those cases failed on Firefox and passed on Chromium and
WebKit.

## Workaround and its cost

`check_draw` in `crates/kandelo-gl/src/gles/draw.rs` sends no draw whose
count is below one primitive of its mode (`primitive_vertices`), for every
index type and for non-indexed draws. Such a draw draws nothing in
OpenGL ES, and all of the draw's errors are still raised first, so no
behavior is given up; the executor receives fewer records.

## Evidence

- In the dEQP run, a failing case alone passed and failed after its
  `draw_elements` sibling. A call trace showed the failing case sending
  the same calls and bytes as the passing one, with different pixels.
- Probes over modes and counts on Firefox 159.0: broken after
  `TRIANGLE_STRIP` 1 and 2, `TRIANGLES` 1 and 2, `TRIANGLE_FAN` 2,
  `LINE_STRIP` 1 and `LINES` 1; not after count 0, `TRIANGLE_STRIP` 3,
  `TRIANGLES` 4 and 5, `LINES` 3, `POINTS` 1 or `LINE_LOOP` 1. Rewriting
  the index buffer was not needed.
- `repro/repro.html` reproduced in two runs on Firefox 159.0 on
  2026-12-08 (2,088 lit pixels before the short draw, 2,604 after), and
  did not reproduce on Chromium 159.0.8154.6 or WebKit 27.2, all macOS.
  Its `UNSIGNED_SHORT` control was unchanged on every engine.

## Why this is not a Kandelo defect

`repro/repro.html` imports no Kandelo code. In a fresh WebGL 2 context it
draws one `TRIANGLE_STRIP` of three strips separated by restart indices,
draws one index from the same buffer, and draws the strip again, counting
lit pixels each time. The control repeats it with `UNSIGNED_SHORT`
indices.

## Draft upstream report

Not filed. Title: WebGL2 UNSIGNED_BYTE drawElements with too few indices
for one primitive disables primitive restart for later draws.

Product/component: Firefox, Core: Graphics: CanvasWebGL. Steps: open
`repro/repro.html`. Expected: the strip lights the same pixels before and
after the one-index draw. Actual: on Firefox 159.0 (macOS) the second
draw lights 2,604 pixels instead of 2,088, as if 0xFF were not a restart;
the `UNSIGNED_SHORT` control is unchanged. A person should confirm on
release Firefox and another OS before filing; reports are human-only.

## Removal criteria

The skip is correct OpenGL ES behavior on any engine, costs one comparison
for each draw and saves the record of an empty one, so it stays. Only the
tags go.
When released Firefox versions that Kandelo supports no longer
reproduce `repro/repro.html`, drop the tags at the skip in `check_draw`
and in `incomplete_primitives_send_no_draw`, and retire this entry.
