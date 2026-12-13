# WEBGL-SRGB-UNPACK-BUFFER-UNDECODED

Status: confirmed.

## Defect

A WebGL 2 `texSubImage2D` or `texSubImage3D` that reads its texels from
a buffer bound to `PIXEL_UNPACK_BUFFER` into an `SRGB8_ALPHA8` image
leaves an image that samples as if it were linear: texels of 128 sample
as 128/255 rather than the sRGB-decoded 55/255 that OpenGL ES 3.0.6
§3.8.16 requires. The same upload from client memory decodes. The
reproduction fills each image completely, so no undefined texel is
read.

## Why Kandelo is affected

The GL driver hands an upload from a pixel unpack buffer to the GPU
executor as a buffer-sourced `texSubImage*`, so WebGL reads the store
in place. A program that fills an `GL_SRGB8` or `GL_SRGB8_ALPHA8`
texture from a pixel unpack buffer then draws too bright.
dEQP-GLES3 `functional.texture.specification.teximage2d_pbo.srgb8_cube`
and `srgb8_alpha8_cube` fail their image comparison on Chromium and
WebKit for that reason.

## Workaround and its cost

The driver uploads into an sRGB image from its own copy of the pixel
unpack buffer's store, as it does client memory
(`crates/kandelo-gl/src/gles/texture.rs`, `upload_source`): it copies
the upload's bytes from the copy, reading the store back from the
executor first when it holds none, as compressed uploads do. Only
uploads into `GL_SRGB8` and `GL_SRGB8_ALPHA8` images from a pixel
unpack buffer take this path. The cost is a copy of the upload's bytes
in the driver and, for a store the driver holds no copy of, one wait
for the read-back. It applies on every engine, Firefox included, so the
driver behaves the same everywhere.

## Evidence

`repro/repro.html` fills an `SRGB8_ALPHA8` cube map (each face), a 2D
texture and a one-layer 2D array texture with texels of 128, from a
pixel unpack buffer and, as controls, from client memory, and samples
each. `?n=` sets the image size (default 4).

- Chromium 159.0.8154.6 (Playwright, macOS, 2026-12-09): reproduced;
  the cube, 2D and 2D array buffer uploads sample 128, every memory
  upload 55.
- WebKit 27.2 (Playwright, macOS, 2026-12-09): reproduced, the same.
- Firefox 159.0 (Playwright, macOS, WebGL renderer "Apple M1, or
  similar", 2026-12-09), a control: not reproduced; every upload
  samples 55.

dEQP's 2D `teximage2d_pbo.srgb8*` cases pass on all three engines;
their 65-pixel rows may take another path in the browsers. The cube
cases, with 64-pixel faces, fail on Chromium and WebKit only.

## Why this is not a Kandelo defect

The reproduction is a standalone WebGL 2 page with no Kandelo code, and
it judges itself against client-memory uploads of the same bytes into
the same formats, which decode.

## Draft upstream report

Not filed.

Title: WebGL 2: texSubImage2D from PIXEL_UNPACK_BUFFER into SRGB8_ALPHA8
samples undecoded.

Steps: open `repro/repro.html`. It creates SRGB8_ALPHA8 textures with
`texImage2D(..., null)` (or `texImage3D` for a 2D array), binds a
`PIXEL_UNPACK_BUFFER` holding texels of 128, calls `texSubImage2D` (or
`texSubImage3D`) with offset 0, unbinds the buffer and samples the
texture.

Expected: red 55 (sRGB decode of 128, ES 3.0.6 §3.8.16), as the same
upload from an ArrayBufferView gives.

Actual: red 128.

## Removal criteria

Released Chrome and Safari versions on which the reproduction no longer
reproduces. Then delete the sRGB branch of `upload_source` and the
two-pass read-back wrappers that exist only for it, tagged
`[RUNTIME-WORKAROUND: WEBGL-SRGB-UNPACK-BUFFER-UNDECODED]`.
