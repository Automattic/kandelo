# Upstream GLES2 CTS on the Rust GL driver

This test-support package builds the complete upstream `deqp-gles2`
executable linked to Kandelo's Rust EGL and OpenGL ES driver,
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

- **Platform.** `src/tcuKandeloSurfacelessPlatform.cpp` replaces the GBM
  platform. It registers one native display factory for
  `EGL_PLATFORM_SURFACELESS_MESA`, reached only through
  `eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY,
  NULL)`. It has no native window or pixmap factory, because the driver has
  pbuffers only (slice 2 ruling S1). Upstream's `eglu::GLContextFactory`
  creates the pbuffer, the ES2 context and the direct-linked GLES2 function
  table. A window or pixmap request gets upstream's own NotSupportedError.
  The EGL loader uses upstream's static EGL 1.4 table and the driver's
  `eglGetProcAddress` for later functions (only `eglGetPlatformDisplay` is
  defined). It never uses `de::DynamicLibrary`.
- **Libraries.** `libkandelo_gl.a` stands in for both `EGL` and `GLESv2`; it
  defines every GLES 2.0 and EGL 1.0–1.4 entry point and
  `eglGetPlatformDisplay`. There is no `gbm` or `drm` and no `libdrm`
  dependency (`DEQP_SUPPORT_DRM` is off; the platform opens no device node,
  and the driver reaches the GPU through the kernel's kgpu device).
- **Driver archive.** The recipe builds `libkandelo_gl.a` itself, from this
  checkout's crates, into its work directory
  (`crates/kandelo-gl/build-archive.sh --out`). The `cargo:kandelo-gl` input
  covers the driver's workspace closure, so the cache key follows the
  driver.
- **Modules.** Only the GLES2 module is built. The EGL module is not needed
  yet.

## Outputs

`deqp-gles2.wasm` (normal SDK link, ABI stamp and full fork-reachable
instrumentation via `--no-sinks`, as in `graphics-cts`) and `deqp-data.zip`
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
```

The runner converts the executable for the trusted memory group with
`sdk/bin/wasm32posix-shared-memory`, boots `BrowserKernel` with a
memory group and the kgpu GPU worker's executor, spawns dEQP on the
memory-group backend and passes `--deqp-surface-type=pbuffer
--deqp-gl-config-name=rgba8888d24s8ms0`. Node has no WebGL 2 renderer, so
the kgpu stack runs in browsers only (decision D4).

Every GLES2 case runs upstream's `glu::resetState` when it ends. It calls
`glTexImage2D` and `glTexParameteri` on the default textures, which the
driver does not model until slice 3's texture task. Until then the driver
aborts there (`kandelo-gl: glTexImage2D not implemented`), and the runner
records every case as a Crash, however its own body went. The
conformance record lists what each case reached before that.
