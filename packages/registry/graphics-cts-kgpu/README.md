# Upstream GLES2 and EGL CTS on the Rust GL driver

This test-support package builds the complete upstream `deqp-gles2` and
`deqp-egl` executables linked to Kandelo's Rust EGL and OpenGL ES driver,
`crates/kandelo-gl`, instead of the SDK's EGL and GLESv2 libraries. It is
how the kgpu stack runs real dEQP (slice 3 plan,
`docs/plans/2026-11-28-rust-gpu-slice3-plan.md`, decision D1). Results are
recorded in [`docs/graphics/kgpu-conformance.md`](../../../docs/graphics/kgpu-conformance.md).

**Removal condition.** Slice 8 of the Rust GPU stack retires this package or
folds it into `graphics-cts`: once the sysroot's `-lEGL`/`-lGLESv2` reach the
Rust driver, `graphics-cts` itself builds this configuration and this
package is deleted.

## What it shares with graphics-cts

It builds the same pinned VK-GL-CTS revision with the same source archive
and hash, and it reads `graphics-cts`'s files by path rather than copying
them:

- `prepare-source.py` and `upstream.json`: the pin check over the archive's
  module and registration files, and upstream's module/data macros;
- `patches/`: the WebAssembly CPU identity and the fail-closed directed
  rounding patches (each documents itself);
- `build-jobs.sh`: the private job-count control.

The build inputs in `build.toml` name those files, so editing them re-keys
this package too. Test sources, registration, assertions and result policies
are upstream's. No test is patched, filtered or given a replacement
expectation.

## What differs

- **Platform.** `src/tcuKandeloSurfacelessPlatform.cpp` replaces
  `graphics-cts`'s platform. It is written for this package from the dEQP
  platform API (`egluNativeDisplay.hpp`, `egluNativeWindow.hpp`) and
  registers two native display factories:
  - `surfaceless` (the default, used by `deqp-gles2`):
    `EGL_PLATFORM_SURFACELESS_MESA`, reached only through
    `eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA,
    EGL_DEFAULT_DISPLAY, NULL)`, with no native window or pixmap factory, so
    a window or pixmap request gets upstream's own NotSupportedError.
  - `gbm` (Rust GPU slice 5 Task 11, used by `deqp-egl` with
    `--deqp-egl-display-type=gbm`): `EGL_KHR_platform_gbm` on a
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
  direct-linked GLES2 function table. The EGL loader uses upstream's static
  EGL 1.4 table and the driver's `eglGetProcAddress` for later functions.
  It never uses `de::DynamicLibrary`.
- **Libraries.** The modules link `EGL` and `GLESv2` by name, in a private
  sysroot where both names are the `kandelo-gl` package's archive
  (`scripts/kandelo-gl-sysroot.sh`, Rust GPU slice 6 ruling H1); it defines
  every GLES 2.0 entry point and every EGL entry point the driver serves.
  The GBM platform links the SDK sysroot's `libgbm.a` and the
  declared `libdrm` dependency's `libdrm.a` (as `graphics-cts` and
  `graphics-cts-egl` take it, so a libdrm revision re-keys the package),
  and the driver's weak GBM window hooks resolve against that libgbm. `DEQP_SUPPORT_DRM` stays off: it
  selects upstream's Linux DRM helpers for Vulkan, which neither module
  uses.
- **Driver.** The driver is the `kandelo-gl` dependency
  (`packages/registry/kandelo-gl`), built once through the normal resolver;
  this recipe no longer runs Cargo. A driver edit re-keys `kandelo-gl`, and
  through its key this package.
- **Modules.** The GLES2 and EGL modules.
- **Import check.** After linking, the build runs
  `scripts/check-kgpu-gl-imports.py` on each executable, the check every
  program moved to kandelo-gl runs. It fails unless the one kgpu import is
  `kandelo.kgpu.v2.__kandelo_kgpu_v2`, no import names GL or EGL, and every
  other module is `env`, `kernel` or a registered program extension that is
  not a kgpu version (`abi/program-extensions.json`). `kandelo.kgpu.v1` and
  unregistered modules are refused.

## Outputs

`deqp-gles2.wasm` (normal SDK link, ABI stamp and full fork-reachable
instrumentation via `--no-sinks`, as in `graphics-cts`), `deqp-egl.wasm`
(the installer's ordinary fork preparation, as in `graphics-cts`) and
`deqp-data.zip`
(the upstream GLES2 data tree rooted at `gles2/`, fork instrumentation
disabled). wasm32 only, like the driver (slice 2 ruling S3).

## Building and running

Build the package and its dependencies through the normal resolver into the
shared source cache and `local-binaries/source-only-v1`:

```sh
scripts/dev-shell.sh bash -c 'export PATH="$KANDELO_DEV_SHELL_TOOL_PATH" && target/aarch64-apple-darwin/release/xtask bootstrap graphics-cts-kgpu'
```

Run a selection in a browser engine:

```sh
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh gles2 firefox info --stack kgpu
scripts/dev-shell.sh bash scripts/run-graphics-cts.sh egl firefox functional.color_clears --stack kgpu
```

The runner converts the executable for the trusted memory group with
`sdk/bin/wasm32posix-shared-memory`, boots `BrowserKernel` with a
memory group and the kgpu GPU worker's executor, and spawns dEQP on the
memory-group backend.

- GLES2 gets `--deqp-surface-type=pbuffer
  --deqp-gl-config-name=rgba8888d24s8ms0` on the surfaceless display.
- EGL gets `--deqp-egl-display-type=gbm --deqp-egl-window-type=gbm
  --deqp-visibility=hidden`, on a kgpu display machine (`gpuDisplay`, with
  the page's display sink attached): only there are a GBM surface's frames
  kgpu BOs the driver can render into (slice 5 rulings G1 and G9).

Node has no WebGL 2 renderer, so the kgpu stack runs in browsers only
(decision D4).
