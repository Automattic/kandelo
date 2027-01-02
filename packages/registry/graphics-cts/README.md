# Upstream GLES2, GLES3 and EGL CTS on the Rust GL driver

This test-support package builds the complete upstream `deqp-gles2`,
`deqp-gles3` and `deqp-egl` executables from a pinned VK-GL-CTS revision, linked to Kandelo's
Rust EGL and OpenGL ES driver (`crates/kandelo-gl`) through the SDK
sysroot's `libEGL` and `libGLESv2`. It is how Kandelo runs real dEQP (slice 3
plan, `docs/plans/2026-11-28-rust-gpu-slice3-plan.md`, decision D1). Results
are recorded in
[`docs/graphics/kgpu-conformance.md`](../../../docs/graphics/kgpu-conformance.md).

## Source and patches

- `upstream.json` and `prepare-source.py`: the pin check over the archive's
  module and registration files, upstream's module/data macros, and the
  package's root composition (`cmake/CMakeLists.txt`) and platform
  (`src/tcuKandeloSurfacelessPlatform.cpp`) copied over the source.
- `patches/`: the WebAssembly CPU identity and the fail-closed directed
  rounding patches (each documents itself). Kandelo's musl exposes
  nearest-only WebAssembly rounding, so the reference oracle reports an
  upstream `InternalError` for a case that needs directed rounding rather
  than computing a nearest-only bound or skipping it. Exact software
  directed reference arithmetic is an open completeness gap.
- `build-jobs.sh`: the private job-count control.

Test sources, registration, assertions and result policies are upstream's.
No test is patched, filtered or given a replacement expectation.

## Platform, libraries and checks

- **Platform.** `src/tcuKandeloSurfacelessPlatform.cpp` is written for this package from the dEQP
  platform API (`egluNativeDisplay.hpp`, `egluNativeWindow.hpp`) and
  registers two native display factories:
  - `surfaceless` (the default, used by `deqp-gles2` and `deqp-gles3` only with
    `KANDELO_CTS_KGPU_SURFACE=pbuffer`): `EGL_PLATFORM_SURFACELESS_MESA`, reached only through
    `eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA,
    EGL_DEFAULT_DISPLAY, NULL)`, with no native window or pixmap factory, so
    a window or pixmap request gets upstream's own NotSupportedError.
  - `gbm` (Rust GPU slice 5 Task 11, used by `deqp-egl`, and since slice 6
    by `deqp-gles2` and `deqp-gles3`, with `--deqp-egl-display-type=gbm`): `EGL_KHR_platform_gbm` on a
    `gbm_device` of `/dev/dri/renderD128`, reached through
    `eglGetPlatformDisplay` and `eglGetDisplay`. Its one window factory
    makes a `gbm_surface` per window, with the config's
    `EGL_NATIVE_VISUAL_ID` as its format and `GBM_BO_USE_RENDERING`, and
    hands it to `eglCreatePlatformWindowSurface` and
    `eglCreateWindowSurface`. A window's size can be read but not changed
    (GBM has no resize). A `gbm_surface` is not on a screen, so no screen
    size or screen readback is claimed, and a requested visibility is
    accepted as given: nothing can observe it. Tests that need resizing,
    screen pixels or pixmaps get upstream's NotSupportedError.

  Upstream's `eglu::GLContextFactory` creates the render contexts and the
  direct-linked GLES2 and GLES3 function tables
  (`DEQP_GLES2_DIRECT_LINK`, `DEQP_GLES3_DIRECT_LINK`). An ES 3.0 context
  needs the `EGL_KHR_create_context` extension string, which upstream
  checks even on an EGL 1.5 display. The EGL loader uses upstream's static
  EGL 1.4 table and the driver's `eglGetProcAddress` for later functions.
  It never uses `de::DynamicLibrary`.
- **Libraries.** The modules link `EGL` and `GLESv2` by name. Both names
  are the SDK sysroot's Rust driver archive (`crates/kandelo-gl`, Rust GPU
  slice 8 ruling F16); it defines
  every GLES 2.0 entry point and every EGL entry point the driver serves.
  The GBM platform links the SDK sysroot's `libgbm.a` and the
  declared `libdrm` dependency's `libdrm.a` (so a libdrm revision re-keys
  the package),
  and the driver's weak GBM window hooks resolve against that libgbm. `DEQP_SUPPORT_DRM` stays off: it
  selects upstream's Linux DRM helpers for Vulkan, which neither module
  uses.
- **Driver.** The driver is a layer of the SDK sysroot, installed by
  `scripts/build-gl-driver.sh`; this recipe runs no Cargo. Its build.toml
  declares the driver's inputs, so a driver edit re-keys this package.
- **Modules.** The GLES2, GLES3 and EGL modules.
- **Import check.** After linking, the build runs
  `scripts/check-kgpu-gl-imports.py` on each executable, the check every
  GL program runs. It fails unless the one kgpu import is
  `kandelo.kgpu.v2.__kandelo_kgpu_v2`, no import names GL or EGL, and every
  other module is `env`, `kernel` or a registered program extension that is
  not a kgpu version (`abi/program-extensions.json`). Any other kgpu
  version and any unregistered module are refused.

## Outputs

`deqp-gles2.wasm` and `deqp-gles3.wasm` (normal SDK link, ABI stamp and
full fork-reachable instrumentation via `--no-sinks`), `deqp-egl.wasm` (the installer's
ordinary fork preparation) and
`deqp-data.zip`
(the upstream GLES2 data tree rooted at `gles2/`, and the GLES3 module's
`gles3/data`, `gles3/shaders` and `gles3/graphicsfuzz` trees, fork instrumentation
disabled). wasm32 only, like the driver (slice 2 ruling S3).

`deqp-gles2-shared.zip`, `deqp-gles3-shared.zip` and `deqp-egl-shared.zip` (Rust GPU slice 6
ruling H8) are the executables' memory-group programs: `shared_memory_from`
outputs, which the normal resolver derives from the instrumented
executables with the SDK translator (`wasm32-kandelo-shared-memory`), each a
ZIP holding `program.wasm`. The driver reaches the GPU only through
`kandelo.kgpu.v2`, which answers only a group member, so these are the
programs the conformance runner launches.

## Building and running

Build the package and its dependencies through the normal resolver into the
shared source cache and `local-binaries/source-only-v1`:

```sh
scripts/dev-shell.sh bash -c 'export PATH="$KANDELO_DEV_SHELL_TOOL_PATH" && target/aarch64-apple-darwin/release/xtask bootstrap graphics-cts'
```

Run a selection in a browser engine:

```sh
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh gles2 firefox info
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh gles3 chromium info
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh egl firefox functional.color_clears
```

The runner builds a guest image the way the shell composer does
(`tests/graphics/cts-guest.ts`): each ordinary executable at `/bin`, and
its packaged grouped output at
`/usr/libexec/kandelo/memory-group/<sha256 of the ordinary>/program.wasm`.
It boots `BrowserComputer` as a kgpu display computer (`displayPort`, with
the page's display sink attached) with the GPU worker's executor, and
launches the ordinary path into a memory group created with the GPU
attribute (`memoryGroup: { create: { memoryBytes, gpu: true } }`), so the
kernel runs the grouped output. Only on a display
computer are a GBM surface's frames kgpu BOs the driver can render into
(slice 5 rulings G1 and G9). A launched process that is not a group
participant (`getMemoryGroupUsage()`) fails the run as an infrastructure
error; no case verdict comes from it.

- GLES2 and GLES3 get `--deqp-egl-display-type=gbm --deqp-egl-window-type=gbm
  --deqp-visibility=hidden --deqp-surface-type=window
  --deqp-gl-config-name=rgba8888d24s8ms0 --deqp-surface-width=512
  --deqp-surface-height=512`: hidden 512x512 GBM windows, the size of the
  slice 5 pbuffers (slice 6 Open decision 4).
  `KANDELO_CTS_KGPU_SURFACE=pbuffer` gives the slice 5 arguments instead,
  `--deqp-surface-type=pbuffer --deqp-gl-config-name=rgba8888d24s8ms0` on
  the surfaceless display, for comparison runs.
- EGL gets `--deqp-egl-display-type=gbm --deqp-egl-window-type=gbm
  --deqp-visibility=hidden`.

Node has no WebGL 2 renderer, so the suite runs in browsers only
(decision D4).
