# CHROMIUM-WEBGL-SNAPSHOT-RECOVERY

Confirmed on Playwright Chromium 153.0.8010.12, build `chromium-1243`,
with the Chromium channel on macOS. The standalone page and worker
contain no Kandelo code.

The worker renders into a preserved WebGL drawing buffer. The page
restarts the GPU process twice and observes the next context generation
each time. In both runs, after the second restoration, eight direct
framebuffer reads were blue while their `createImageBitmap(canvas)`
snapshots were transparent. Simulating both losses with
`WEBGL_lose_context` kept the snapshots correct in two control runs.

On Chromium on macOS, Kandelo captures restored KMS frames with
`readPixels` and converts the pixels to a bitmap with the correct row
order. Capture preserves WebGL framebuffer and pixel-pack state. One
device-sized scratch image is reused behind the existing in-flight
frame fence.

For a human upstream report, run `repro/repro.html` from a local server
with Chromium's `--enable-gpu-benchmarking` flag. Expect bitmaps from a
restored canvas to match its framebuffer, including after repeated
GPU process restarts. Include the browser build, OS, current-frame
direct pixel values, and snapshot pixel values.
