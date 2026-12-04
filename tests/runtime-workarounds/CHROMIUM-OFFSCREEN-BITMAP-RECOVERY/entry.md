# CHROMIUM-OFFSCREEN-BITMAP-RECOVERY

Confirmed on Playwright Chromium 153.0.8010.12, build `chromium-1243`,
with the Chromium channel on macOS. The reproduction uses Web APIs
and two dedicated workers. It contains no Kandelo code.

A worker transfers a WebGL snapshot through a MessagePort. After a real
GPU process restart, the sender confirms green pixels and the display
worker still acknowledges the frames. The canvas tied to the display
worker's `bitmaprenderer` remains transparent. Both attempts reproduced
the transparent output. Select `?display=2d` on the same page to run the
control with a 2D display context. It showed green after the restart.

Kandelo uses a software 2D display context on Chromium on macOS. Copy
compositing replaces the full plane, including transparent cursor
pixels. Retirement clears both surfaces in the display worker before
it acknowledges the retirement sequence.

For a human upstream report, run `repro/repro.html` from a local server
in Chromium with `--enable-gpu-benchmarking`. Expect the acknowledged
green frames to reach the visible canvas after restart. Include the
browser build, OS, standalone files, and 2D control result.
