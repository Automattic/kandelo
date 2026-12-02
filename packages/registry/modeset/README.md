# modeset

`modeset` is the program of the shell image's modeset computer
(`/usr/bin/modeset`): a GLES2/EGL port of Pavel Dobryakov's WebGL fluid
simulation (github.com/PavelDoGreat/WebGL-Fluid-Simulation) with bloom,
sun rays and shading, on KMS. It opens `/dev/dri/card0`, renders each
frame through EGL on a GBM window, swaps, and waits on a real
`drmModePageFlip`; the mouse (`/dev/input/mice`) splats dye. The source is
`programs/modeset.c`; `build-modeset.sh` builds it for wasm32.

## The GL driver

Since Rust GPU slice 6 (ruling H1) the program's `-lEGL -lGLESv2` are the
Rust driver, through the [`kandelo-gl`](../kandelo-gl/README.md)
package: the recipe links in a private sysroot whose two archives are the
driver's (`scripts/kandelo-gl-sysroot.sh`) and checks the linked program
with `scripts/check-kgpu-gl-imports.py` (its one GPU import is
`kandelo.kgpu.v2`, and no import names GL or EGL). libgbm and libdrm stay
the SDK sysroot's.

## Outputs

- `modeset` (`modeset.wasm`): the ordinary program, at `/usr/bin/modeset`.
- `modeset-shared` (`modeset-shared.zip`): its memory-group program
  (`shared_memory_from = "modeset"`, fork instrumentation disabled),
  which the shell composer installs under
  `/usr/libexec/kandelo/memory-group/`.

The modeset computer is a kgpu display machine and runs the grouped
program. The ordinary output finds no GPU outside a memory group:
`eglInitialize` fails with one `kandelo-gl` diagnostic, which names the
dock and `kandelo-page-terminal --display=kms COMMAND`, and the program
exits (ruling H2; [architecture](../../../docs/architecture.md), Known
gaps, "Moved programs draw only on a kgpu display machine"). Evidence:
`host/test/kgpu-demos.test.ts` (Node, the WebGL 2 double) and
`apps/browser-demos/test/kandelo-kgpu-demos.spec.ts` (Firefox, WebKit,
Chromium).

No man pages: the program is a demo with no options.
