# Rust GPU slice 7: bring-up of the shipped GL programs on kgpu, Firefox then WebKit then Chromium — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every GL program that a shipped image launches runs on kgpu, and a person can operate it normally without stalls or visual defects, in Firefox, then WebKit, then Chromium. That covers Sway with Foot, Cage, ScummVM, Freeciv, the SDL2 playground and modeset (the design's list), and LÖVE and ffplay (shipped GL programs outside it; Open decision 1). The desktops become kgpu display machines, and wlroots' GLES2 renderer runs on `kandelo-gl`. The four `test.fail()` cases that name slice 7 pass. Fast regression replays guard the result. After this slice, slice 8 is a deletion: the old stack, the G1 opt-in and `kandelo.kgpu.v1` go, and the sysroot switches, with no program left needing bring-up.

**Architecture:**
- **wlroots on kandelo-gl.** The wlroots library is unchanged. It compiles against the Khronos headers, which do not change. Cage and Sway link `kandelo-gl` at their final link, through the private-sysroot helper from slice 6 (`scripts/kandelo-gl-sysroot.sh`). The driver gains the Khronos extensions that wlroots requires: `EGL_EXT_platform_base`, `GL_EXT_texture_format_BGRA8888` and `GL_EXT_unpack_subimage`, plus `GL_EXT_read_format_bgra`. They are lowered in the driver's upload staging and readback, so no wlroots patch is needed.
- **Buffers between processes.** wlroots allocates its scanout and cursor buffers through libgbm's modifier entry points. These are GPU-tier, so on a display machine they are kgpu BOs (G1). It renders into each one through a dma-buf EGLImage renderbuffer and commits it with atomic KMS, which on a display machine becomes ring-ordered display records (slice 5 Task 8a).
  - **Foot** sends `wl_shm` buffers, which wlroots uploads as BGRA textures.
  - **GL clients** (SDL2 on Wayland: Freeciv, ScummVM) send `libwayland-egl` fronts, which are XBGR8888 kgpu BOs, over `linux-dmabuf`. wlroots samples them through dma-buf EGLImages. Each submission lists only the BOs it touches (F19).
- **Display machines everywhere a shipped GL program runs.** The `cage`, `sway`, `sway-sfwbar`, `love`, `ffplay` and `ffmpeg-video` profiles become grouped kgpu display machines (H3), as the four demo computers did in slice 6. `kms-gl-scanout` then has no profile left.
- **Replays.** Recorded command streams are defined once in Rust and replayed through a fresh executor in a GPU worker. Each is compared with expected images that a person reviewed on each engine.

**Tech stack:** Rust no_std (`kandelo-gl`, `kgpu-stream`, `gpu-executor`), `runtime-core`, package recipes (bash, meson), `scripts/kandelo-gl-sysroot.sh`, `scripts/check-kgpu-gl-imports.py`, `web-libs/kandelo-session`, `apps/browser-demos`, `host/src/kgpu`, the shell image builder, Vitest (Node, WebGL 2 double), Playwright (Firefox, WebKit, Chromium), and dEQP-GLES2 and dEQP-EGL with `--stack kgpu`.

**Spec:** `docs/plans/2026-11-27-rust-gpu-driver-design.md`. These sections apply:
- Intent, Goals ("Programs usable", "Browsers in this order");
- Constraints ("Graphics memory groups": WebKit group defects are in scope; "Moving programs into the group");
- Testing and acceptance ("Fast regression replays", "Live usability", "Measured account");
- Delivery slices 7 and 8, and the slice 4b note on rulings E10 and E11;
- Risks ("WebKit group defects", "Library size", "Recorded browser defects").

The slice 1–6 plans and ledgers hold rulings R1–R22, S1–S17b, E1–E13, F1–F19, G0–G13 and H0–H12. The current behavior is described by:
- `docs/architecture.md`: "Kernel GPU execution (kgpu)" and its Known gaps, and the Cage and Sway sections;
- `docs/shared-memory-groups.md`;
- `docs/browser-support.md`: "kgpu display (`gpuDisplay`)";
- `docs/graphics/kgpu-conformance.md`;
- `docs/measurements/2026-12-01-kgpu-demos-smoke.md` (its slice 7 table) and `docs/measurements/2026-12-01-kgpu-display-memory.md`.

These are the authorities, at registry.khronos.org:
- EGL 1.5;
- EGL_EXT_platform_base, EGL_KHR_platform_gbm, EGL_EXT_image_dma_buf_import(_modifiers), EGL_ANDROID_native_fence_sync and EGL_KHR_wait_sync;
- GL_EXT_texture_format_BGRA8888, GL_EXT_unpack_subimage, GL_EXT_read_format_bgra, GL_KHR_robustness, GL_EXT_texture_rg and GL_OES_required_internalformat;
- OpenGL ES 2.0.25 and GLSL ES 1.00.

For KMS and syncobj, the authority is the Linux DRM uAPI as `docs/architecture.md` implements it. For the Wayland protocols, it is the protocol XML that wlroots 0.20.2 and Sway 1.12 build against.

## Census: what wlroots, Sway, Cage and Foot need, against kandelo-gl today

Static facts, established read-only for this plan. Task 0 Step 1 confirms the wlroots rows in the pinned source, because some come from strings in the built library.

### wlroots 0.20.2's renderer and allocator

Evidence: `strings` of the built archive `~/.cache/kandelo/libs/wlroots-0.20.2-rev2-wasm32-abi56-835cfb08…/lib/libwlroots-0.20.a`, and the recipe `packages/registry/wlroots/build-wlroots.sh` (`-Drenderers=gles2 -Dallocators=gbm -Dbackends=drm,libinput`).

**EGL**

| wlroots needs | Evidence | kandelo-gl today |
|---|---|---|
| `EGL_EXT_client_extensions` | message "EGL_EXT_client_extensions not supported" | listed (`crates/kandelo-gl/src/egl/display.rs`, `CLIENT_EXTENSIONS`) |
| `EGL_EXT_platform_base` and `eglGetPlatformDisplayEXT` through `eglGetProcAddress` | message "EGL_EXT_platform_base not supported"; the string `eglGetPlatformDisplayEXT` | **missing**. The client string deliberately omits it, and `egl/entry.rs` `procs!` has no `eglGetPlatformDisplayEXT` (display.rs comment above `CLIENT_EXTENSIONS`). |
| `EGL_KHR_platform_gbm` | message "KHR_platform_gbm not supported" | listed |
| `EGL_KHR_no_config_context` or `EGL_MESA_configless_context`, and `EGL_KHR_surfaceless_context` | message "EGL_KHR_surfaceless_context not supported" | both listed in `DISPLAY_EXTENSIONS`. Not yet tested on the GBM display with `EGL_NO_SURFACE`: Task 1 adds the test. |
| `EGL_KHR_image_base`, `EGL_EXT_image_dma_buf_import(_modifiers)`, and the procs `eglCreateImageKHR`, `eglDestroyImageKHR`, `eglQueryDmaBufFormatsEXT` and `eglQueryDmaBufModifiersEXT` | strings | listed and exported. Images are made from kgpu BOs only: one plane, LINEAR, four 32-bit formats, not external-only (`egl/image.rs`). |
| `EGL_EXT_create_context_robustness` | string | listed |
| `EGL_ANDROID_native_fence_sync`, `EGL_KHR_wait_sync`, and the procs `eglCreateSyncKHR`, `eglWaitSyncKHR` and `eglDupNativeFenceFDANDROID`. These make the renderer's `timeline` feature. | strings | listed and exported (`egl/sync.rs`) |
| Optional: `EGL_EXT_device_base`, `_query`, `_enumeration`, `_drm`, `_drm_render_node` and `EGL_EXT_platform_device` (`eglQueryDevicesEXT`, `eglQueryDeviceStringEXT`, `eglQueryDisplayAttribEXT`); `EGL_KHR_debug`; `EGL_IMG_context_priority`; `EGL_MESA_device_software`; `EGL_KHR_display_reference` | strings; message "EGL_EXT_device_query not supported" | not listed. wlroots is expected to fall back to the GBM device's fd as the renderer's DRM fd (Task 0 Step 1 confirms). |

**GL**

| wlroots needs | Evidence | kandelo-gl today |
|---|---|---|
| `GL_EXT_texture_format_BGRA8888` | message "BGRA8888 format not supported by GLES2" | **missing**. The `EXTENSIONS` string is in `crates/kandelo-gl/src/gles/mod.rs`, and no BGRA path exists in `gles/`. |
| `GL_EXT_unpack_subimage` | message "GL_EXT_unpack_subimage not supported" | **missing**. `glPixelStorei` (`gles/entry.rs`) has no `UNPACK_ROW_LENGTH`, `SKIP_ROWS` or `SKIP_PIXELS`. |
| `GL_EXT_read_format_bgra` (pixel reads, screencopy) | message "Cannot read pixels: missing GL_EXT_read_format_bgra extension" | **missing** |
| `GL_OES_EGL_image` | string | listed |
| Optional: `GL_OES_EGL_image_external` | string; the shader text `#extension GL_OES_EGL_image_external : require` | not listed. The driver reports no external-only formats, so the path is not taken. |
| `GL_KHR_robustness` (`glGetGraphicsResetStatusKHR`), which drives wlroots' renderer-lost event | strings, no EXT variant | **EXT only** (`glGetGraphicsResetStatusEXT`; slice 5 Open decision 4). Open decision 2. |
| Optional: `GL_KHR_debug`, `GL_EXT_disjoint_timer_query`, `GL_EXT_texture_norm16`, `GL_EXT_texture_type_2_10_10_10_REV`, `GL_OES_texture_half_float_linear` | strings | half-float linear is listed. The rest are not, and wlroots runs without them. |

**Allocator and buffers**

| wlroots needs | Evidence | kandelo-gl and the kernel today |
|---|---|---|
| Scanout buffers from `gbm_bo_create_with_modifiers` | message "gbm_bo_create_with_modifiers failed"; `docs/architecture.md` Cage section, "Rendering" | libgbm makes `SCANOUT\|RENDERING` BOs from the modifier entry points GPU-tier (`libc/glue/libgbm_stub.c`, `modifier_usage_wants_gpu_tier`). The plain `gbm_bo_create` path keeps `SCANOUT` on the CPU tier. On a display machine the GPU tier is a kgpu BO (G1). |
| Rendering into its own BOs: dma-buf EGLImage, renderbuffer sibling, framebuffer object, `EGL_NO_SURFACE` | wlroots' gles2 design; the procs above | supported (G9). Sibling targets are not y-flipped (slice 5 Open decision 8, which names wlroots). |
| Cursor buffers from the same allocator, on the cursor plane | wlroots' DRM backend | the kernel queues kgpu cursor BOs (`crates/runtime-core/src/dri/kgpu/display_tests.rs`, `kgpu_cursor_queues_bo_entry_held_until_replaced`), and the presenter composites a `CursorImage::Kgpu` (`crates/gpu-executor/src/presenter.rs`) |
| Atomic KMS: TEST_ONLY, commits and IN_FENCE_FD | architecture Cage section, "Display" | on a display machine, atomic effects are display records (`crates/runtime-core/src/dri/atomic.rs`, `display_attached()`). A kgpu fence queued before the commit does not delay the latch (`kgpu_writer_fence_does_not_delay_latch`). There is no `IN_FORMATS`, and `DRM_CAP_ADDFB2_MODIFIERS` is 0 (`dri/ioctl_kms.rs`, `dri/kms.rs`). |
| Explicit sync: `DRM_CAP_SYNCOBJ_TIMELINE` | wlroots and Sway enable `linux-drm-syncobj-v1` when both the renderer and the backend have `timeline` | the kernel answers 1 on both nodes (`crates/runtime-core/src/dri/sync_tests.rs`, `syncobj_caps_are_advertised_on_render_and_primary_nodes`), so **the explicit-sync path is live on kgpu**. That path is new; Task 2 tests it. |
| `linux-dmabuf` v4 feedback needs the renderer's DRM fd | wlroots design | the expected source is the GBM fallback (Task 0 Step 1) |

### Clients and compositors

| Program | GL need | Evidence |
|---|---|---|
| Foot | **none**. Foot draws with pixman into `wl_shm`. | `packages/registry/foot/package.toml` `depends_on` has no GL; architecture "Wayland compositor": "upstream Foot … ordinary shared-memory pool allocation" |
| swaybar, swaynag, swaymsg, swaybg | none (cairo or no drawing) | sway and swaybg recipes |
| SDL2 Wayland clients (Freeciv, ScummVM inside a desktop) | EGL on Wayland with kandelo-gl (slice 5 Task 10) | alpha-less window configs only (Known gaps); fronts are XBGR8888 kgpu BOs |
| Cage and Sway | link `wlroots` and therefore `-lEGL -lGLESv2` at their final link | `build-cage.sh` and `build-sway.sh`. The grouped outputs `cage-shared`, `sway-shared`, `swaybar-shared`, `swaymsg-shared`, `swaynag-shared` and `foot-shared` already exist. |
| Profiles today | `cage`, `sway` and `sway-sfwbar`: `kms`, `kms-gl-scanout`, `evdev-input`, `memory-group` | `packages/registry/shell/source-rootfs-shell-demo-profiles.json` |

### Global build inputs a change would re-key

- `libc/glue` is a global input of every package (`tools/xtask/src/build_deps.rs`, the sysroot input list). It contains `libgbm_stub.c` and `libwayland-egl.c`.
- So is `scripts/package-build-roots.sh`, which is why slice 6 put its helper in `scripts/kandelo-gl-sysroot.sh`.
- `libc/glue/libwayland-egl.c` includes `gl_abi.h`. Under the clean room, nobody in this slice follows that include. If slice 7 must change libwayland-egl, the change is written from its own hooks (`wayland-native.h`, `gbm_window.h`) only.

### Shipped GL programs (Open decision 1's list)

| Program | Shipped (shell image) | GL at run time | Today | This slice |
|---|---|---|---|---|
| modeset, sdl2-demo, Freeciv client, `scummvm-static` | yes | yes | kgpu (slice 6) | after the first frame (Tasks 4–6) |
| cage, sway | yes, lazy files | yes, wlroots GLES2 | old stack | Tasks 1–3 |
| foot, swaybg, swaybar | yes | no | — | must carry no kgpu import |
| sfwbar (Sway with SFWBar) | yes | link only: GTK3 static libs pull `libEGL`, `libGLESv2` and `libwayland-egl` (`gtk3/build-gtk3.sh` `LIBS`). Its GL strings are libepoxy's dispatch tables. Run-time GL use is not established. | old-stack archives linked | Task 0 Step 3 proves it makes no GL call, and Task 3 pins that on its display machine |
| LÖVE (`love`; part of the browser-memory cycle) | yes, lazy archive | yes: SDL2 KMSDRM plus GLES2 (`build-love.sh` links `libEGL.a` and `libGLESv2.a` by path) | old stack, ordinary machine | Task 7 |
| ffplay (`ffplay`, `ffmpeg-video` profiles) | yes (`ffmpeg`) | yes: SDL2 KMSDRM, which always uses EGL | old stack, ordinary machine | Task 8 |
| plugin `scummvm` (SCUMM drops on Shell, DOS and retro computers; ordinary terminals) | yes | yes | old stack; cannot run grouped (side modules) | Task 9 (Open decision 3) |
| retro emulators, dosbox-pure, tyrquake, fbdoom | yes | no: `/dev/fb0` | — | none. Task 0 records no GL import. |
| labwc | no (retired from the gallery and default build; its specs `test.skip`) | — | — | link-only at slice 8 |
| wayland-demo, waybar, the gtk3 demos, Qt (`-DINPUT_opengl=no`) | not in the shell image | — | — | link-only at slice 8 |
| `graphics-cts` (legacy runner), the old-stack test fixtures in `scripts/build-programs.sh` | test only | — | — | slice 8 deletes or ports them; Task 15 lists them for slice 8 |

## Rulings carried into this slice

- **G1 stays per-machine until slice 8.** This slice makes more machines display machines through `kgpu-display`. It does not delete the choice, `kms-gl-scanout`, the kernel worker's presenters or `kandelo.kgpu.v1`.
- **F16 and the slice-8 version batch stay in slice 8.** These wait for its world rebuild:
  - the kandelo-cc freshness stamp;
  - the `kgpu_v2::ERRORS` additions, including that a v2 context create may answer `EINTR` while it waits for a device restart (Task 3 ruling T1; Task 3 review M4);
  - v2 in `libc/glue/kandelo-link-imports.txt`;
  - the removal of v1 and `<kandelo/kgpu.h>`;
  - the non-blocking-submit flag;
  - the sysroot switch.

  No task edits `libc/`, `crates/program-abi`, the musl overlay, the SDK sysroot or `scripts/package-build-roots.sh` (ruling J7).
- **H2.** A moved package switches whole, with no old-stack variant beside it. Its ordinary output loses GL outside a group (iteration 1b).
- **H6.** Activities do not cross machine kinds. Once every shipped GL program is on kgpu (Tasks 7–8), no old-stack `kms` Activity is left to refuse.
  - **Ruling from the slice 6 review (I2):** only KMS and GL launches are grouped; framebuffer launches stay ordinary.
- **Sized R8/RG8 (slice 6 Task 4 ruling).** The driver follows `GL_EXT_texture_rg`'s text (`GL_INVALID_VALUE`). The six dEQP cases are a documented disagreement until Task 10 settles whether dEQP gates them on `GL_OES_required_internalformat`.
- **Left to this slice by slices 5 and 6** (each answered by a ruling below):
  - E10 and E11 refusals (J13);
  - CPU-tier dma-buf EGLImages (J14);
  - the dropped mid-frame Wayland resize and alpha configs on Wayland windows (J7);
  - FBO flips sharing a run with a pre-flushed stream (Task 1);
  - the WebKit blank page at a machine switch, and the unexplained memory-switch timeout (Task 12).
- **The SDL2 WebKit "opaque scanout" Escape case** in the first triage table passed 3/3 once `0173143926` fixed the DRM-master slot (smoke note, rerun section). It needs no task. Task 12 checks it stays green.
- **The Freeciv "quit stall"** was the stale master slot plus the spec's letterbox aim (slice 6 review I1). It is replaced by Task 4.
- **wasm32 only, browser-first.** Node keeps the null backend. With the WebGL 2 double as the factory, Node runs the same driver for bounded bring-up checks.
- **Repository rules.**
  - Every build and test goes through `scripts/dev-shell.sh`.
  - One vitest or Playwright run at a time. Runs over 10 minutes go through `scripts/agent-job start`. A subagent does not wait on whole-tree builds.
  - Never `git stash`, `git reset --hard` or `git checkout -- <path>`. Stage explicit paths.
  - Commit titles are `Area: Purpose`, with bodies wrapped at 72 columns. Push after every task step that commits.
  - Host target triple: `aarch64-apple-darwin`.
  - **Builds.** Package work uses `./run.sh partial shell <pkgs>`. Before building, announce the image and packages, and that the maintainer can ask for a full build. One rebuild at a time. Check `df` first, and stop if less than 5 GiB is free.
  - **No edits in the worktree while a long build or suite runs.** Code written meanwhile goes in a side worktree under `.scratch/` and is cherry-picked afterwards (slice 6 practice).
  - **Never patch the ported software** (wlroots, Sway, SDL, LÖVE, FFmpeg, ScummVM, Freeciv) to work around a Kandelo gap. The fix goes in the driver, kernel, executor, session or app.

## Scope decisions for this slice (J0–J14)

(Letter I is skipped: review findings use I1, I2 and so on.)

- **J0. What "done" means.** The design's bar is that "a person can operate each program normally without stalls or visual defects".
  - **Per program**, it is met when, on an engine:
    - its program spec passes in full, with no `test.fail()` naming slice 7 and no case skipped for a kgpu reason;
    - the desktop configs' cases that run it pass;
    - its regression replay matches the reviewed image (Task 11);
    - the manual check (Task 15) found no defect.
  - **Every defect found is fixed at its layer**: driver, executor, kernel, session, app or spec retarget. The only alternative is a documented boundary: a WebGL 2 or browser limit, or an engine defect with a `tests/runtime-workarounds/` entry ("suspected" until a standalone reproduction exists). Such a boundary needs the maintainer's acceptance, recorded in the ledger. Slice 6's "record for later" bucket does not exist in this slice.
  - Performance is recorded against the old stack (Task 14) and is not a gate. A stall a person would notice is a defect.
- **J1. Engines in order, each with a bar.**
  - **Firefox (Tasks 1–11).** Every program in the census table meets J0 on Firefox.
    - Chromium-only Freeciv cases (the spec skips them elsewhere) are triaged in Task 4, on Chromium, because no Firefox run can reach them.
  - **WebKit (Task 12).** Every program meets J0 on WebKit, including the group defects WebKit exposes (design: "fixing the group defects WebKit exposes is in scope"). The round ends by rerunning the Firefox bar.
  - **Chromium (Task 13).** The same bar, then a rerun of the Firefox and WebKit bars.
  - A fix in a later round that touches shared code reruns the earlier engines' affected specs before it commits.
- **J2. The desktops are kgpu display machines.**
  - **Profiles.** `cage`, `sway` and `sway-sfwbar` declare `kgpu-display` in place of `kms-gl-scanout`, and keep `memory-group` and `evdev-input`.
  - **Linking.** `cage` and `sway` link `kandelo-gl` through `kandelo_package_use_kandelo_gl` and pass `scripts/check-kgpu-gl-imports.py`. `swaybar`, `swaynag`, `swaymsg`, `swaybg` and `foot` must pass `--no-gpu`.
  - **wlroots** is a static library compiled against unchanged headers, so it neither changes nor re-keys. Its `package.toml` comment ("the host's WebGL2 bridge") is not edited in this slice, because an edit would re-key it, Cage, Sway and labwc. Slice 8 rewrites it.
  - **The pixman renderer** (`WLR_RENDERER=pixman`) keeps working on a display machine: its dumb buffers are CPU scanout, which the presenter shows. `kandelo-sway.spec.ts` keeps its pixman restart case.
- **J3. wlroots' needs are met by Khronos extensions in the driver, not by wlroots patches or environment variables.**
  - **`EGL_EXT_platform_base`.** The client extension, plus `eglGetPlatformDisplayEXT`, `eglCreatePlatformWindowSurfaceEXT` and `eglCreatePlatformPixmapSurfaceEXT`, defined as the EXT forms of the core 1.5 entry points. The pixmap form keeps answering `EGL_BAD_MATCH`, as the core one does.
  - **`GL_EXT_texture_format_BGRA8888`.**
    - `BGRA_EXT` is accepted as both the format and the internal format of `glTexImage2D` and `glTexSubImage2D` with `UNSIGNED_BYTE`. WebGL 2 has no BGRA, so the driver stores the texture as RGBA8 and swizzles the bytes while it copies them into upload staging. That copy already happens, because GL consumes client memory at the call.
    - A BGRA texture's `GL_TEXTURE_INTERNAL_FORMAT`-style answers stay BGRA.
    - A BGRA image re-specified as RGBA (or the reverse) is a new image.
    - BGRA is not color-renderable (the extension adds none), so a BGRA texture attached to a framebuffer is incomplete.
  - **`GL_EXT_unpack_subimage`.** `UNPACK_ROW_LENGTH`, `UNPACK_SKIP_ROWS` and `UNPACK_SKIP_PIXELS` are modeled state, answered by `glGet*`. They are applied during the same staging copy, so the stream carries tightly packed rows and no stream op changes.
  - **`GL_EXT_read_format_bgra`.** `glReadPixels` with `BGRA_EXT` and `UNSIGNED_BYTE`, `UNSIGNED_SHORT_4_4_4_4_REV_EXT` or `UNSIGNED_SHORT_1_5_5_5_REV_EXT` reads RGBA from WebGL and converts in the driver after the readback, under the caller's pack alignment. It is also the implementation-chosen read format of a BGRA-capable framebuffer only if the extension says so. Task 1 Step 1 checks the extension text.
  - **No `EGL_EXT_device_*`,** if Task 0 confirms wlroots falls back to the GBM device fd. If it does not, Open decision 5 applies.
- **J4. The explicit-sync path stays as wlroots and Sway decide.**
  - The driver exposes native fence and wait syncs, and the kernel reports `DRM_CAP_SYNCOBJ_TIMELINE`, so Sway creates `linux-drm-syncobj-v1`, and wlroots' render pass exports a sync file per frame into a timeline syncobj and commits with `IN_FENCE_FD`.
  - No `WLR_*` environment variable or profile setting turns this off. A defect on that path is fixed in the kernel or the driver.
  - Task 2 tests it on Node and Task 3 in the browser.
- **J5. Compositor recovery after a kgpu reset (Open decision 2).** wlroots learns of a lost context only through `glGetGraphicsResetStatusKHR`, and then emits its renderer-lost event, on which Sway and Cage make a new renderer.
  - *Default:* expose `GL_KHR_robustness` for ES 2.0 contexts beside `GL_EXT_robustness`. That means:
    - `glGetGraphicsResetStatusKHR`, `glReadnPixelsKHR`, `glGetnUniformfvKHR` and `glGetnUniformivKHR`;
    - `GL_CONTEXT_LOST_KHR` as the error after a loss;
    - the KHR rules for commands that return values after a loss.

    This revisits slice 5 Open decision 4, which deferred KHR to ES 3.0, because a target program now depends on it. With the default, a kgpu device reset must leave Sway and Cage drawing again without a reboot (Task 3, `desktop_recovers_after_gpu_reset`).
- **J6. Every shipped GL program gets kgpu bring-up here** (Open decision 1, the census table), so that slice 8 deletes without porting.
  - **LÖVE and ffplay** move as the four demos did in slice 6:
    - their package links `kandelo-gl`;
    - each GL output gains a grouped output;
    - each profile becomes a grouped kgpu display machine;
    - each output that uses no GPU passes `--no-gpu`.
  - **The plugin `scummvm`** follows Open decision 3.
  - **sfwbar** is proven to make no GL call. If it makes one, it is brought up like LÖVE.
- **J7. No global-input edits.**
  - This slice does not edit `libc/glue` (libgbm, libwayland-egl), `libc/`, `scripts/package-build-roots.sh` or the sysroot.
  - Two fixes would need libwayland-egl:
    - the mid-frame resize deferral (slice 5 Open decision 7);
    - ARGB Wayland fronts, which alpha window configs need.

    Each is made only if a target program is shown to need it, and then lands per Open decision 4.
  - Task 3 checks, with a spec case, whether Sway's tiling resizes of SDL2 clients hit the dropped resize.
- **J8. Fast regression replays (slice 6 Open decision 9).**
  - **Format.** One capture format, `kgpu-replay` v1, defined once in Rust (`crates/kgpu-stream/src/replay.rs`). It holds:
    - a header naming `KGPU_STREAM_VERSION`, `KGPU_PROTOCOL_VERSION`, the GPU-worker shell interface version and the captured program's digest;
    - the executor's input in ring order: control records, BO creates, submissions with their command bytes, every payload range they name copied into a compact replay backing with descriptors rewritten to it, and display records.
  - **Capture.** A test-only switch on the GPU worker (`GpuWorkerInit.capture`) records what the executor consumed, from the session's start to a named present.
    - JavaScript only moves bytes; the format and the selection are Rust's.
    - Capture is unavailable in production builds' default options and needs no guest change.
  - **Replay.**
    - **Browser.** `apps/browser-demos/test/kgpu-replay.spec.ts` runs each replay through a fresh executor in a GPU worker, with no kernel. It feeds completions in order and compares the presenter's final frame with the expected image for that engine, saved after a person reviewed it.
    - **Native.** `cargo test -p kandelo-gpu-executor replay_` decodes and plans every committed replay against the recording backend, and asserts no fault.
  - **Version mismatch** fails loudly: "replay recorded at stream version N; this executor is M; re-record with `scripts/record-kgpu-replays.sh`". No compatibility path.
  - **Storage:** Open decision 6.
- **J9. The measured account** (design, "Measured account") compares Sway with Foot against the pre-switch develop, on all three engines. It covers terminal open and close, focus latency, CPU and browser memory. It is recorded, not a gate (Task 14, Open decision 9).
- **J10. Versions.**
  - **Unchanged:** `ABI_VERSION` 56 and the program digest.
  - **`HOST_ADAPTER_VERSION`** changes only if a task changes the kernel Wasm boundary, and then extends 44's history line without bumping again.
  - **`KGPU_STREAM_VERSION`** (23) and the executor interface (13) are bumped once per task that adds ops or worker messages. Task 1 is expected to need none (J3's lowering is in the driver). Task 11 adds worker messages, so it bumps the interface.
  - **Build revisions.** Every changed recipe or image metadata bumps its package's `build.toml` revision: `cage`, `sway`, `love`, `ffmpeg`, `shell`, `game-import`, and any other a task touches.
- **J11. Memory.**
  - The browser-memory cycle's Cage, Sway, Sway-SFWBar and LÖVE steps become display machines, beside Freeciv. Its GPU-worker probe (slice 6 Task 8) must see each realm create one GPU worker and terminate it.
  - WebKit's footprint for a display machine was not measured in slice 6. Task 12 measures it for Sway.
  - No budget gate is added (slice 6 Open decision 7 stands), unless WebKit's constrained profile fails.
- **J12. Retargeted specs keep their meaning.** An assertion changes only for a display-path fact, and the new line names the fact it replaces:
  - the renderer label (`webgl2-gl` → `kgpu`);
  - the canvas that carries pixels (the sink canvas);
  - the cursor plane (composited, not a canvas);
  - the letterbox: aims and samples go through `data-kms-geometry` and `kmsModePixelToClient` (`web-libs/kandelo-session/src/kms-pointer.ts`), and no assertion that the canvas fits the mode's aspect.
- **J13. E10 and E11 (strict invariance and uniform-precision link rules).**
  - *Default:* keep them as GLSL ES 1.00 states them.
  - A target program refused by one is reported to the maintainer with the shader pair and the rule (Open decision 7), and is not worked around in the program.
- **J14. CPU-tier dma-buf EGLImages stay `EGL_BAD_MATCH` (slice 5 Open decision 5).** They are added only if Task 0 or bring-up shows a shipped client sends a CPU-tier dma-buf to a desktop. A refused import in a desktop is a `wlr_linux_dmabuf` failure visible to the client, never a silent blank window.

## Global constraints

- **Clean room.** Never open `host/src/webgl/**`, `libc/glue/libglesv2_stub.c`, `libc/glue/libegl_stub.c` or `libc/glue/gl_abi.h`, and never follow an include of `gl_abi.h`. That covers `libc/glue/libwayland-egl.c`'s include: read that file only for its `_wpk_*` hooks.
  - Do not learn the old stack's behavior from strings in old-stack-linked binaries either.
  - Do not read the architecture doc's description of the old stack's internals.
  - The old-stack Sway is a baseline only for black-box measurement and screenshots (Tasks 5 and 14).
- **The old stack is untouched.** These stay as they are:
  - `host/src/webgl`, the `host_gl_*` imports and the C GL and EGL libraries;
  - the kernel worker's presenters;
  - `kms-gl-scanout` in `demo-config.ts`, even with no profile left using it;
  - the old-stack specs.

  Slice 8 deletes them.
- **Rust decides.** Lowering, staging, replay format and selection, reset status and every guest-visible GL behavior stay in Rust. TypeScript moves bytes, constructs machines and shows state.
- **Never wait unless the GPU must answer.** Every new GL entry point answers from the model except reads. Each new call gets a native round-trip count test (zero kgpu calls for `glPixelStorei`, `glGetString` and BGRA uploads before a flush).
- **Truthful failure.** A shipped program that cannot run where it is launched fails with one diagnostic naming the boundary, never a fallback. No spec is weakened; failures are fixed or become maintainer-accepted boundaries (J0).
- **Boot inputs are untrusted.** New profile features are validated as in H3. Replay files are test fixtures, never loaded by production code.
- **Main-thread and persistent-realm memory rules** hold for every display machine: the sink receives ImageBitmaps only.

## Review focus

1. **wlroots on the driver.**
   - Pinned in Task 1:
     - `wlroots_init_sequence_on_gbm` replays wlroots' EGL and GL initialization calls in order;
     - `bgra_upload_swizzles_in_staging` and `unpack_subimage_repacks_rows` check pixel values;
     - `bgra_read_converts`;
     - `platform_base_ext_entry_points`.
   - Pinned in Task 2: `sway_gles2_composites_foot_and_gl_client`, on Node with the double.
   - The extension strings must not change what other programs do unnoticed. Advertising `GL_EXT_unpack_subimage` and `GL_EXT_texture_format_BGRA8888` can switch ScummVM's and SDL's upload paths, so Task 6 reruns the four demo specs after Task 1.
2. **Cross-process buffers and sync.** The behaviors to check:
   - A client's frame is never sampled before its writes retire, and the compositor's reads never serialize the client's next frame (F19).
   - The explicit-sync path latches only after the render-pass fence.
   - A client that dies holding a buffer frees it.

   Pinned in Task 2: `explicit_sync_commit_waits_for_render_fence`, `client_exit_releases_dmabuf_bo`.
3. **Display machines for desktops.**
   - The sink attaches once.
   - Pointer input maps through the letterbox.
   - Switching away retires the GPU worker.
   - A GPU reset leaves the desktop drawing again (J5).

   Pinned in Task 3 and in the browser-memory probe (Task 15).
4. **No program is left on the old stack** that a shipped image launches with GL. Pinned in Task 15 Step 1: `shipped_gl_programs_link_kandelo_gl`, a check over the shell image's metadata and each program's imports.
5. **Replays cannot pass vacuously.**
   - A replay whose capture ended before its named present fails.
   - An expected image that is one flat color is refused.
   - A version mismatch fails loudly.

   Pinned in Task 11.
6. **Retargets keep meaning (J12).** Every changed assertion names the display-path fact it replaces. None was deleted to make a case pass.

---

### Task 0: Census and bounded investigations (no commit)

Each step ends in a written finding in the ledger (`.superpowers/sdd/2026-12-02-rust-gpu-slice7-plan/progress.md`). Scratch goes under `.scratch/s7-census-<run>/`.

- [ ] **Step 1: wlroots, Sway and Cage source facts.**
  - Stage the pinned wlroots 0.20.2, Sway 1.12 and Cage 0.3.1 sources read-only into scratch, as their recipes stage them (`kandelo_package_stage_primary_source`).
  - Confirm each census row in `render/egl.c`, `render/gles2/renderer.c`, `render/gles2/texture.c`, `render/allocator/gbm.c`, `backend/drm/` and Sway's `server.c`. Record which checks are fatal and which optional.
  - Record:
    - whether `wlr_egl_dup_drm_fd` falls back to the GBM device fd;
    - the gbm usage flags and modifiers the allocator passes with no `IN_FORMATS` and `ADDFB2_MODIFIERS` 0;
    - the conditions under which Sway creates `linux-drm-syncobj-v1`;
    - the calls the render pass makes at its end (flush or native fence);
    - every GL call the gles2 renderer makes, as the list Task 1's `wlroots_init_sequence_on_gbm` and Task 2 must cover.
  - A row that differs from the census is corrected in the ledger and becomes a step at the head of Task 1.
- [ ] **Step 2: LÖVE and ffplay names.** As slice 6 Task 0 Steps 1–3, and adding the step slice 6 missed (its half-float finding):
  - **Link-time names.** List the undefined `egl*` and `gl*` names of each program's objects, against `llvm-nm --defined-only` of the `kandelo-gl` archive.
  - **Run-time names.** List the names each program asks of `SDL_GL_GetProcAddress` and `eglGetProcAddress`, and what it does on NULL.
  - **Extension strings.** List every extension string the program tests with `SDL_GL_ExtensionSupported` or by searching `glGetString(GL_EXTENSIONS)`, and what each one changes: a path taken, or a refusal. LÖVE uses glad, and its `OpenGL.cpp` gates VAOs, instancing, map-buffer-range, sync objects, depth formats and NPOT on extensions.
  - **Configs.** Record each EGL config request against the GBM configs.
  - **Shaders.** List LÖVE's built-in shader prologues, as E10 and E11 candidates.
  - A missing name, an unsatisfiable config, or an extension whose absence breaks the program is a driver gap. It goes at the head of Task 7 or 8, with a native test.
- [ ] **Step 3: Run-time GL in sfwbar and the plugin `scummvm`.**
  - **sfwbar.** Find whether GDK 3 creates an EGL display or GL context in sfwbar's normal run. Read GDK's Wayland GL entry points in the pinned GTK source, and confirm with a Node run of `sfwbar` under Sway on the pixman renderer with an `eglInitialize` call counter. An `LD_PRELOAD`-free method: run it on a display machine, where old-stack GL answers `ENODEV` with the named diagnostic, and look for that diagnostic.
  - **Plugin `scummvm`.** Record which `dlopen`s it makes at start and at game load. Open decision 3 depends on it.
  - **Non-GL programs.** Record that `retro-emulators`, `dosbox-pure`, `tyrquake` and `fbdoom` have no GL import, with `scripts/check-kgpu-gl-imports.py --no-gpu` run in report mode.
- [ ] **Step 4: dEQP's sized R8/RG8 gating.**
  - Read the pinned VK-GL-CTS revision (`a119e62de3bb38dae67f05abee8acd011e0c729c`): `modules/gles2/functional/es2fFboCompletenessTests.cpp` and `modules/glshared/glsFboUtil.cpp`.
  - Record which extension string or combination makes `GL_R8` and `GL_RG8` `TEXTURE_VALID`, and whether `GL_OES_required_internalformat` appears in the table.
  - The finding decides Task 10.
- [ ] **Step 5: Freeciv shade bands, first look.**
  - From the existing Firefox and Chromium screenshots (`.context/s6t4/`, `.context/s6fix/`), measure the bands: period in mode pixels and in display pixels, direction, and whether they move with the pane's size.
  - Record the hypotheses Task 5 tests:
    - the presenter's letterbox scaling filter;
    - SDL's renderer texture scaling;
    - a lowering of the texture's format;
    - shader precision;
    - Freeciv's own gradient.
- [ ] **Step 6: The baseline for Task 14.** Name the pre-switch develop commit (the merge base of `t3/finish-gles3-webgpu-compat` with `develop`, or the current `develop` if the maintainer prefers; Open decision 9). Write the commands that build its partial shell image in a side worktree. Do not build yet.
- [ ] **Step 7: No commit.** Append the findings to the ledger, and file each driver gap into the task it blocks.

### Task 1: The driver meets wlroots' requirements (J3, J5)

**Files:**
- Modify:
  - `crates/kandelo-gl/src/egl/{display.rs,entry.rs}`: `EGL_EXT_platform_base`, and the three EXT entry points in `procs!`;
  - `crates/kandelo-gl/src/gles/{mod.rs,entry.rs,state.rs,texture.rs,format.rs}`: the BGRA format, unpack state, staging repack and swizzle, and BGRA reads;
  - `crates/kandelo-gl/src/gles/stubs.rs`: only if a name moves out of the stubs;
  - for Open decision 2, `crates/kandelo-gl/src/gles/{mod.rs,state.rs,entry.rs}` and `egl/context.rs`: `GL_KHR_robustness`.
- Test:
  - `crates/kandelo-gl/src/gles/{texture_tests.rs,tests.rs}` and `crates/kandelo-gl/src/egl/tests.rs`;
  - a new `crates/kandelo-gl/src/egl/wlroots_tests.rs`;
  - `crates/gpu-executor/src/tests.rs`, for the FBO-flip case.
- Docs: the `EXTENSIONS` and `CLIENT_EXTENSIONS` comments state why each extension is there and how it is lowered.

**Interfaces:**

```rust
// egl/entry.rs — EGL_EXT_platform_base (EXT forms of the 1.5 entry points; EGLint attributes)
pub unsafe extern "C" fn eglGetPlatformDisplayEXT(platform: EGLenum, native: *mut c_void, attribs: *const EGLint) -> Handle;
pub unsafe extern "C" fn eglCreatePlatformWindowSurfaceEXT(dpy: Handle, cfg: Handle, native: *mut c_void, attribs: *const EGLint) -> Handle;
pub unsafe extern "C" fn eglCreatePlatformPixmapSurfaceEXT(dpy: Handle, cfg: Handle, native: *mut c_void, attribs: *const EGLint) -> Handle;
// gles — new modeled state: UNPACK_ROW_LENGTH_EXT 0x0CF2, UNPACK_SKIP_ROWS_EXT 0x0CF3, UNPACK_SKIP_PIXELS_EXT 0x0CF4; BGRA_EXT 0x80E1
// Open decision 2 (default): glGetGraphicsResetStatusKHR, glReadnPixelsKHR, glGetnUniformfvKHR, glGetnUniformivKHR; GL_CONTEXT_LOST_KHR 0x0507
```

- [ ] **Step 1: Write the failing tests.**
  - `platform_base_ext_entry_points`:
    - the client string lists `EGL_EXT_platform_base`;
    - `eglGetProcAddress` returns all three names;
    - `eglGetPlatformDisplayEXT(EGL_PLATFORM_GBM_KHR, gbm)` gives the same display as the core call;
    - an `EGLint` attribute list is accepted where the core form takes `EGLAttrib`.
  - `wlroots_init_sequence_on_gbm`, against the recording backend and a GBM test device, in Task 0 Step 1's order:
    - the client extension query;
    - `eglGetPlatformDisplayEXT`;
    - `eglInitialize`;
    - the display extension query;
    - `eglQueryDmaBufFormatsEXT` and `eglQueryDmaBufModifiersEXT`;
    - `eglCreateContext(EGL_NO_CONFIG_KHR, robustness attributes)`;
    - `eglMakeCurrent(EGL_NO_SURFACE)`;
    - `glGetString(GL_EXTENSIONS)`, which contains every extension wlroots treats as fatal.

    Each call succeeds, and the whole sequence makes no kgpu call beyond context creation.
  - `bgra_upload_swizzles_in_staging`: a 3×2 `BGRA_EXT` `glTexImage2D` and a sub-image upload produce staged RGBA bytes, swapped per pixel, and the recording backend's texture is RGBA8.
  - `unpack_subimage_repacks_rows`: with row length 7, skip rows 1 and skip pixels 2, a 3×2 upload stages exactly the selected texels, tightly packed. `glGetIntegerv` answers each value, and setting them makes zero kgpu calls.
  - `bgra_read_converts`: `glReadPixels(BGRA_EXT, UNSIGNED_BYTE)` of a known RGBA framebuffer returns swapped bytes under pack alignments 1, 4 and 8, and the 4444 and 1555 REV forms.
  - `bgra_texture_not_renderable`: a BGRA texture attachment is `FRAMEBUFFER_INCOMPLETE_ATTACHMENT`, and errors follow the extension text.
  - `fbo_flip_after_preflushed_next_frame` (executor; slice 5 Task 10 review M6): one context renders into FBO-sibling BO A, flushes, starts BO B and flushes again, then a display record flips A. Assert:
    - A is shown;
    - B's writes are not zeroed or faulted by the flip;
    - the display record ended the context run.
  - Open decision 2's default, `khr_robustness_after_loss`: after a reset, `glGetGraphicsResetStatusKHR` reports the reset once; every later call's error is `GL_CONTEXT_LOST_KHR`; query commands return as KHR specifies; the EXT entry points keep their answers.
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.** Then rebuild the archive (`crates/kandelo-gl/build-archive.sh`) and check `kgpu-gl-link`.
- [ ] **Step 4: Run.**
  - `scripts/dev-shell.sh cargo test -p kandelo-gl -p kandelo-gpu-executor -p kgpu-stream --target aarch64-apple-darwin`.
  - `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-*.test.ts'`.
  - Rebuild `graphics-cts-kgpu` (`cargo xtask bootstrap graphics-cts-kgpu`) and rerun on Firefox dEQP-GLES2 `functional.texture`, `functional.fbo`, `capability.extensions` and `functional.read_pixels`. There must be no new Fail against slice 6's 1,362/35/367/0. Record each case that the new extensions move.
- [ ] **Step 5: Commit** `GL: Meet wlroots' EGL and GL requirements in kandelo-gl`, and push. The body names J3 and, if Open decision 2's default holds, J5.

### Task 2: Cage and Sway link kandelo-gl, with Node bring-up (J2, J4)

**Files:**
- Modify:
  - `packages/registry/cage/{package.toml,build.toml,build-cage.sh,README.md}`: depend on `kandelo-gl`; call `kandelo_package_use_kandelo_gl cage` before meson; run the import check on `cage.wasm`.
  - `packages/registry/sway/{package.toml,build.toml,build-sway.sh}`: the same for `sway`; `--no-gpu` for `swaybar`, `swaynag` and `swaymsg`.
  - `packages/registry/swaybg` and `packages/registry/foot`: an import check only (`--no-gpu`). These are recipe edits, which bump their revisions. If the check can run from the image builder instead, do that and leave them untouched.
- Create:
  - `host/test/kgpu-desktop.test.ts`;
  - rows in `docs/measurements/2026-12-01-kgpu-program-size.md` for `cage` and `sway`, before and after.
- Test helpers: `host/test/wlroots-session.ts` gains a display-machine variant: `NodeKernelHost({ experimentalMemoryGroup, kgpuDisplay: {}, kgpuWebGL2Factory })` with grouped launches.

- [ ] **Step 1: Write the failing tests** (Node, WebGL 2 double):
  - `cage_gles2_presents_on_kgpu_display`: grouped `cage -- foot` on a display machine with no `WLR_RENDERER`.
    - wlroots chooses GLES2, which the syslog line names.
    - At least 10 atomic commits latch kgpu BOs as display records.
    - The double records a BGRA→RGBA upload of Foot's buffer.
    - The cursor plane carries a kgpu BO.
    - After SIGTERM, `devicePinnedFrames` is 0.
  - `sway_gles2_composites_foot_and_gl_client`: grouped `sway` with a config that starts `foot` and `kgpu-egl-wayland`'s client half (or the SDL2 playground on Wayland).
    - The client's XBGR8888 BO is imported as a dma-buf EGLImage in Sway's context.
    - Sway's submissions list it READ only.
    - The client's next frame does not wait for Sway's read (F19).
  - `explicit_sync_commit_waits_for_render_fence`: with timeline syncobj live (J4), a commit's `IN_FENCE_FD` comes from the render pass's native fence, and the flip latches only after that submission retires.
  - `client_exit_releases_dmabuf_bo`: killing the GL client while Sway holds its buffer leaves no leaked BO once Sway releases it.
  - `pixman_sway_on_display_machine_scans_out_cpu_bo`: `WLR_RENDERER=pixman` on a display machine presents dumb buffers through the CPU scanout path.
  - Keep `host/test/{sway,cage,foot}-smoke.test.ts` (pixman, ordinary machines) unchanged. They must still pass.
- [ ] **Step 2: Confirm they fail.**
- [ ] **Step 3: Build.** Announce first, then run `./run.sh partial shell cage sway swaybg foot desktop-data bibata-cursor-theme`, through agent-job. Check that `wlroots`' cache key is unchanged (`wlroots_key_unchanged`, read with the resolver's key printer).
- [ ] **Step 4: Run.**
  - The new file and the three smoke files.
  - `host/test/kgpu-*.test.ts`, with no regression.
  - The import checks.
  - The size note.
- [ ] **Step 5: Commit** `Desktops: Link Cage and Sway to kandelo-gl`, and push. The body states that wlroots did not change and the desktops stay old-stack machines until Task 3.

### Task 3: The desktops become kgpu display machines (J2, J5, J7, J12)

**Files:**
- Modify:
  - `packages/registry/shell/source-rootfs-shell-demo-profiles.json`: `cage`, `sway` and `sway-sfwbar` replace `kms-gl-scanout` with `kgpu-display`;
  - `packages/registry/shell/build.toml` (revision);
  - `images/vfs/scripts/build-source-rootfs-shell-image.ts`: only if the desktop command table names a backend or feature.
- Retarget, per J12:
  - `apps/browser-demos/test/{kandelo-cage,kandelo-sway,kandelo-sfwbar,kandelo-memory-switch}.spec.ts`;
  - `test/support/{trusted-cage.ts,wayland-desktop.ts}`;
  - `trusted-desktop-capacity.check.ts`.
- Remove the `test.fail()` marks:
  - `trusted-cage.check.ts`, "trusted Cage runs a packaged Freeciv local game after quit and relaunch";
  - `trusted-scummvm.check.ts`;
  - `kandelo-scummvm-wayland.spec.ts`;
  - any other the census or slice 6 added.
- Create:
  - `apps/browser-demos/test/support/kms-geometry.ts`: shared aim and sample helpers over `parseKmsGeometry` and `kmsModePixelToClient`, moved out of `kandelo-kgpu-demos.spec.ts`;
  - `apps/browser-demos/test/kgpu-desktop.spec.ts`.
- Docs: `docs/architecture.md`, the Cage and Sway sections' "Rendering" paragraphs and the gates. These describe the kgpu path (driver, kgpu BOs, display records, explicit sync) and say nothing of the old stack's internals.

- [ ] **Step 1: Write the failing spec** `kgpu-desktop.spec.ts`. For `cage` and `sway`:
  - the surface controls show `kgpu`;
  - Foot's prompt is readable in the sink canvas;
  - typing reaches Foot;
  - a click aimed through the geometry focuses a window (Sway: two Foots, the second focused);
  - `desktop_recovers_after_gpu_reset` (J5 default): a forced kgpu loss through the test hook; within 10 s Sway draws again (Foot's prompt redraws) with no reboot, and the device state passes `restarting`, then `up`;
  - `sfwbar_makes_no_gl_call` (`sway-sfwbar`): no "old-stack GL is not served" line appears in syslog or the console for 60 s, and the panel paints;
  - `tiled_sdl_client_resizes` (J7): an SDL2 Wayland client (Freeciv's client under Sway) is tiled, then a second window halves it. Within two frames, the client's next committed buffer has the new size. A failure here is evidence for Open decision 4, not a reason to weaken the case;
  - switching to `shell` retires the GPU worker;
  - no console or page errors.
- [ ] **Step 2: Build the partial image** (announced): `./run.sh partial shell cage sway swaybg foot sfwbar desktop-data bibata-cursor-theme freeciv-browser-bundle scummvm-static curl unzip python-browser-bundle sysklogd`. Then `./run.sh browser --partial`.
- [ ] **Step 3: Run on Firefox.**
  - The new spec.
  - The retargeted desktop specs.
  - `playwright.canonical-shared-desktop.config.ts` and `playwright.shell-shared-desktop.config.ts`, which now include the four former `test.fail()` cases.
  - Fix every failure under J0. Each fix gets a test at the failing layer.
- [ ] **Step 4: Run** `host/test/kgpu-desktop.test.ts` again, plus the session and app vitest suites.
- [ ] **Step 5: Commit** `Images: Run Cage and Sway on kgpu display machines`. The body names J2 and the partial image. Push.

### Task 4: Retarget the Freeciv spec, then triage its cases one by one

**Files:**
- Modify: `apps/browser-demos/test/kandelo-freeciv.spec.ts`. Route its roughly 200 coordinate sites (`nativePosition`, `waitForPanel`, and the positions built from the canvas's bounding box) through `test/support/kms-geometry.ts`, for both aims and pixel samples. Drop the canvas-fits-the-mode expectation (around line 681, "cursor pixels and menu targets stay aligned…"), with a J12 comment. The case keeps its alignment checks in mode pixels.
- Record: a new section in `docs/measurements/2026-12-01-kgpu-demos-smoke.md` (or a slice 7 note beside it): each case, its engine, before and after.

- [ ] **Step 1: Write the support helper's own tests:** `support/kms-geometry.test.ts`, covering letterboxed and pillarboxed rectangles, DPR 1 and 2, and the round trip from mode pixel to client to mode pixel.
- [ ] **Step 2: Retarget mechanically.**
  - One commit holds only coordinate routing.
  - A reviewer can check the diff with `git diff --word-diff`: no assertion's expected value changes, except the dropped fit expectation.
- [ ] **Step 3: Run Firefox** (the spec without `@slow`, then with it). Every case passes, or is triaged in Step 4.
- [ ] **Step 4: Run Chromium.** Most Freeciv cases run only there (J1). Re-triage each of the slice 6 table's cases:
  - the nine panel and game-start cases at each density;
  - "fresh profile uses CSS resolution" at 1x;
  - the two "quit an active game" and "quitting returns focus" cases.

  For each failure, establish the cause separately: aim, timing, a driver or executor defect, or input mapping. Fix it at its layer with a test, under J0. A defect that only Chromium shows is fixed here, because the Firefox bar cannot reach it.
- [ ] **Step 5: Commit** `Tests: Aim the Freeciv spec through the published display geometry`, then one commit per fixed defect. Push.

### Task 5: The Freeciv shade bands

**Files:** decided by the root cause. Candidates:
- the presenter's scaling in `crates/gpu-executor/src/{presenter.rs,scanout.rs}` and the WebGL 2 backend's present draw (`host/src/kgpu/webgl2-backend.ts`);
- texture format lowering in `crates/kandelo-gl/src/gles/{texture.rs,format.rs}`;
- the emitter's precision.

**Test:** `apps/browser-demos/test/kgpu-present-scaling.spec.ts`, or a driver test at the failing layer.

- [ ] **Step 1: Reproduce and measure,** with superpowers:systematic-debugging. Run Freeciv's main menu at three pane sizes on Firefox and Chromium. For each band, record the period in display and mode pixels.
- [ ] **Step 2: Compare** with the old stack's main menu, taken from a black-box screenshot of the pre-switch develop build (Task 0 Step 6's worktree). Do not read old-stack code.
- [ ] **Step 3: Bisect the pipeline.** Each step isolates one stage:
  - read the frame BO back before the presenter (`glReadPixels` in a test build, or the replay capture of Task 11 if it is ready);
  - present at an integer scale;
  - force highp.
- [ ] **Step 4: Fix** at the stage that introduces the bands, with a failing test first. For example, if the presenter scales with `NEAREST` at a non-integer ratio, a spec that presents a known gradient at a 1.5× ratio and checks monotonic columns.
- [ ] **Step 5: Commit** `<Area>: <the fix in human terms>`. Push.

### Task 6: modeset, the SDL2 playground and ScummVM to J0 on Firefox

**Files:** the four demo specs (`kandelo-{modeset,sdl2,scummvm,freeciv}.spec.ts`), and whatever the fixes touch.

- [ ] **Step 1: Run** each spec in full on Firefox, including `@slow` cases, after Task 1's extensions. Task 1's extensions may change ScummVM's and SDL's upload paths, so this is also Task 1's regression check.
- [ ] **Step 2: Play** through the cases a person would do. Add a case wherever a spec does not cover it:
  - ScummVM: start a freeware game (Mystery House, already covered), save, load, and quit to the launcher;
  - modeset: resize the pane while it runs;
  - SDL2: switch shader presets, and audio on;
  - Freeciv: start a local game and end a turn, covered in Task 4.
- [ ] **Step 3: Fix** each defect under J0, with a test at its layer.
- [ ] **Step 4: Commit** each fix separately. Push.

### Task 7: LÖVE on kgpu (J6)

**Files:**
- Modify:
  - `packages/registry/love/{package.toml,build.toml,build-love.sh,README.md}`: depend on `kandelo-gl`; call `kandelo_package_use_kandelo_gl love …` so that `$WASM_POSIX_SYSROOT/lib/libEGL.a` and `libGLESv2.a` (named by path in `DRI_LIBS`) are the driver's; add the `love-shared` output (`shared_memory_from = "love"`, fork instrumentation disabled); run the import check.
  - The `love` profile in `source-rootfs-shell-demo-profiles.json`: `executionBackend: "memory-group"` and `kgpu-display`.
  - `apps/browser-demos/test/{kandelo-love,kandelo-memory-switch}.spec.ts`: retargeted per J12.
  - `host/test/love-audio.test.ts`: launched grouped, if it runs the GL binary.
- Create: `host/test/kgpu-demos.test.ts` gains `love_first_swap_on_kgpu_display`.

- [ ] **Step 1: The driver gaps from Task 0 Step 2,** each with a native test first.
- [ ] **Step 2: Write the failing tests.**
  - Node: grouped LÖVE (pong) reaches its first `eglSwapBuffers` and answers a key.
  - Browser: `kandelo-love.spec.ts` shows `kgpu`, and every game in the Games menu starts and takes input.
- [ ] **Step 3: Build** (announced): `./run.sh partial shell love …`, through agent-job.
- [ ] **Step 4: Run** on Firefox: the LÖVE spec in full, and `kandelo-memory-switch.spec.ts` alone. Its LÖVE step now asserts `kgpu` and that the GPU worker retired.
- [ ] **Step 5: Commit** `Demos: Run LÖVE on kgpu`. Push.

### Task 8: ffplay on kgpu (J6)

**Files:**
- Modify:
  - `packages/registry/ffmpeg/{package.toml,build.toml,build-ffmpeg.sh,README.md}`: depend on `kandelo-gl` and use its private sysroot, so `sdl2.pc`'s `-lEGL -lGLESv2` reach the driver; add `ffplay-shared`; `ffplay` passes the check, and `ffmpeg` and `ffprobe` pass `--no-gpu`.
    - `ffplay` keeps its fork instrumentation for the ordinary output, as Sway does.
    - The build is long: through agent-job, with no edits while it runs.
  - The `ffplay` and `ffmpeg-video` profiles: `memory-group` and `kgpu-display`.
  - `apps/browser-demos/test/kandelo-ffmpeg.spec.ts`, per J12.
- Test: `host/test/kgpu-demos.test.ts` gains `ffplay_testsrc_frames_on_kgpu_display`: grouped `ffplay -f lavfi testsrc` presents at least 10 frames with luminance (YUV) textures in the double, and exits with `-autoexit`.

- [ ] **Step 1: The driver gaps from Task 0 Step 2.** **Step 2: Failing tests.** **Step 3: Build.** **Step 4: Run** on Firefox: the FFmpeg spec, including Big Buck Bunny playback with audio for 60 s, with no stall. This check is separate from audio audibility: browser tests stay quiet.
- [ ] **Step 5: Commit** `Demos: Run ffplay on kgpu`. Push.

### Task 9: The plugin ScummVM engine and SCUMM imports (Open decision 3)

**Maintainer ruling (2026-12-03): alternative (a), grouped side modules in general, replaces the default (b) below.** The task as run (brief `task-9-brief.md` in the slice ledger): the loader drops the two-name allow-list and loads any side module through its content-addressed translated variant, failing before allocation without one; the package resolver derives the variants (`tools/xtask/src/shared_memory_side_modules.rs`); the plugin `scummvm` links `kandelo-gl` and runs grouped on the ScummVM computer, its dock, SCUMM drops and the desktops; SCUMM drops on computers that are not display machines are refused with the boundary named until slice 8; `scummvm-static` is deleted. The text below is the superseded default.

The superseded default, (b):

**Files:**
- `packages/registry/game-import` (the SCUMM handler), `web-libs/kandelo-session/src/image-activities.ts` and `terminal-request.ts`;
- the shell image metadata (`profiles.*.exchange`);
- `apps/browser-demos/test/kandelo-scummvm.spec.ts` and a drop case on the Shell computer;
- docs: `docs/browser-support.md`, the ScummVM section, and the architecture Known gaps.

- [ ] **Step 1: Write the failing tests.**
  - `scumm_drop_on_display_machine_uses_static_engine`: a SCUMM drop on any kgpu display machine starts `scummvm-static`, grouped, with `--display=kms`.
  - `scumm_drop_on_ordinary_machine_is_unavailable`: on a computer that is not a display machine, the drop is refused before any launch. The reason names the boundary ("SCUMM games run on a kgpu display machine; every computer becomes one at the switch") and does not fail silently.
- [ ] **Step 2: Implement.** The plugin `scummvm` package stays in the image, unused by any import path. Slice 8 removes it with the old stack, or keeps it, per the maintainer.
- [ ] **Step 3: Run** the session tests and the ScummVM spec on Firefox.
- [ ] **Step 4: Commit** `Images: Send SCUMM games to the static engine on kgpu machines`. Push.

With alternative (a), grouped side modules, this task becomes its own design: a separate plan, since it is shared-memory-group platform work.

### Task 10: The sized R8/RG8 dEQP disagreement

- [ ] **Step 1:** Use Task 0 Step 4's finding.
  - **If dEQP marks sized `R8`/`RG8` texture-valid under `GL_EXT_texture_rg` alone,** the slice 6 ruling stands. Record the table rows and the extension text side by side in `docs/graphics/kgpu-conformance.md`, and close the item.
  - **If it gates them on `GL_OES_required_internalformat`, alone or with texture_rg,** the six cases ran because of a dEQP table defect. Record that the same way.
  - **Exposing `GL_OES_required_internalformat`**, which would make sized internal formats legal in `glTexImage2D`, is Open decision 8. Its default is no, because no target program uses it.
- [ ] **Step 2: Commit** `Docs: Record why dEQP's sized R8 and RG8 cases fail`. Push.

### Task 11: Fast regression replays (J8)

**Files:**
- Create:
  - `crates/kgpu-stream/src/replay.rs` (format, writer and reader);
  - `crates/gpu-executor/src/replay.rs` (the native replay driver and the `replay_` tests);
  - `host/src/kgpu/replay-capture.ts` (byte moving only);
  - `apps/browser-demos/test/kgpu-replay.spec.ts`;
  - `scripts/record-kgpu-replays.sh`;
  - `tests/graphics/replays/README.md` (method, review rule, re-record command);
  - the replays and expected images (Open decision 6).
- Modify:
  - `host/src/kgpu/{gpu-worker.ts,protocol.ts}`: `GpuWorkerInit.capture`, and the capture messages. This bumps the executor interface (J10).
  - `crates/gpu-executor/src/lib.rs`: the capture hook. The executor reports each consumed record and the payload ranges it resolved.

**Interfaces:**

```rust
// kgpu-stream/src/replay.rs
pub const REPLAY_VERSION: u16 = 1;
pub struct ReplayHeader { pub stream: u16, pub protocol: u16, pub shell_iface: u16, pub program_sha256: [u8; 32], pub present: u32 }
pub fn write_replay(header: &ReplayHeader, records: &[ReplayRecord], out: &mut impl Write) -> Result<(), ReplayError>;
pub fn read_replay(bytes: &[u8]) -> Result<Replay, ReplayError>; // ReplayError::Version{ recorded, current } on mismatch
```

- The replays are: Sway with two Foots; Cage with Foot; the ScummVM launcher; Freeciv's main menu and an early-game map; the SDL2 playground's default shader; a modeset frame; LÖVE pong; an ffplay test pattern frame.
- Each is captured on Firefox. A person reviews the expected image per engine; the Firefox image is reviewed in this task, WebKit's and Chromium's in Tasks 12 and 13.

- [ ] **Step 1: Write the failing tests.**
  - `replay_roundtrip`: write, then read, then the same records.
  - `replay_version_mismatch_fails_loudly`.
  - `replay_without_named_present_fails`.
  - `flat_expected_image_refused`.
  - `replay_<program>_plans_without_fault` (native), per replay.
  - The browser spec compares within a per-channel tolerance of 2/255, with at most 0.1% of pixels over it, and attaches a diff image on failure.
- [ ] **Step 2: Implement** the format, capture, native replay and browser replay.
- [ ] **Step 3: Record** with `scripts/record-kgpu-replays.sh` on the partial image. The script runs each program's spec with capture on, and writes each replay with its manifest entry: program digest, versions, size.
- [ ] **Step 4: Visual review.**
  - Put each expected image in front of the maintainer, or record the reviewer's description in the ledger, before committing it.
  - An image showing a defect is not committed. The defect goes back to its task.
- [ ] **Step 5: Run** the native tests and the replay spec on Firefox. Each replay takes seconds.
- [ ] **Step 6: Commit** `Tests: Replay recorded kgpu streams against reviewed images`. Push.

### Task 12: WebKit round, including group defects (J1)

**Files:** decided by the defects. Record in `docs/measurements/2026-12-0x-kgpu-webkit-bringup.md`.

- [ ] **Step 1: Run the Firefox bar's whole set on WebKit,** one run at a time:
  - every program spec, the desktop configs, `kgpu-desktop.spec.ts` and `kgpu-replay.spec.ts`, after reviewing WebKit's expected images;
  - `kandelo-memory-switch.spec.ts` alone, three times.
- [ ] **Step 2: Repeated live desktop replacement** (design constraint: "repeated live desktop replacement can time out there"). Run Sway → Cage → Sway-SFWBar → shell, 10 cycles, with `shared-desktop-lifecycle.check.ts`. Record each time-out or blank page.
- [ ] **Step 3: Debug each failure** to a root cause (superpowers:systematic-debugging). Fix it at its layer if it is in Kandelo: group admission, retirement, the kernel-worker detach, kgpu or the session. Carried leads:
  - the blank page when the graceful kernel-worker detach timed out (slice 5 ledger);
  - the memory-switch timeout of 34 minutes (slice 6 ledger, not reproduced);
  - the JSC entries `JSC-GROUP-MUTEX-STORE-STALL`, `JSC-BLOCKED-WAIT-GC-STARVATION`, `JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN` and `JSC-TERMINATE-ATOMICS-WAIT-LEAK`.

  An engine defect gets a `tests/runtime-workarounds/` entry under its rules ("suspected" without a standalone reproduction). Any workaround carries `[RUNTIME-WORKAROUND: <ID>]` at every site, and the maintainer accepts it as a boundary.
- [ ] **Step 4: Measure** a Sway display machine's footprint on WebKit (J11). Slice 6 has no WebKit number.
- [ ] **Step 5: Rerun the Firefox bar.** Commit each fix separately. Push.

### Task 13: Chromium round (J1)

- [ ] **Step 1:** Run the whole set on Chromium, after reviewing Chromium's expected images. That includes the Freeciv cases Task 4 fixed and the SDL2 cursor case.
- [ ] **Step 2:** Fix each defect under J0. Chromium's synchronous `getError` cost (slice 4b measurement) is a performance fact for Task 14, not a defect, unless a person would notice it as a stall.
- [ ] **Step 3:** Rerun the Firefox and WebKit bars. Commit each fix. Push.

### Task 14: The measured account for Sway with Foot (J9)

**Files:** create `apps/browser-demos/test/kgpu-desktop-account.spec.ts` (a measurement, excluded from default runs) and `docs/measurements/2026-12-0x-sway-foot-kgpu-account.md`.

- [ ] **Step 1: Write the measurement spec.** On the `sway` machine it records:
  - time from Alt+Return to Foot's first prompt pixels;
  - time from `exit` to the window's removal;
  - focus latency, from a click aimed at an unfocused Foot to its border color change;
  - CPU time over 30 s of idle and of `yes | head -c 50M` scrolling, from the engine's process tree, read once each;
  - browser memory, from `performance.measureUserAgentSpecificMemory` where an engine has it, else one OS RSS snapshot.

  It reports medians of 10 runs.
- [ ] **Step 2: Baseline.** Build the pre-switch develop's partial image in a side worktree (Task 0 Step 6). Run the same spec there on three engines, one at a time.
- [ ] **Step 3: kgpu.** Run it on this branch on three engines.
- [ ] **Step 4: Write the note.** Method, engine versions, each number with its spread, and what was not measured. It is recorded, not gated. Commit `Docs: Measure Sway with Foot on kgpu against the old stack`. Push.

### Task 15: Validation, docs and PR text

- [ ] **Step 1: Build the canonical products** through agent-job: the full shell image and browser products. No edits to the worktree until every job in Steps 1–5 has ended.
  - Then run `shipped_gl_programs_link_kandelo_gl` (`tests/package-system/` or `images/vfs/scripts/*.test.ts`): for every program the shell image installs, either the program passes the kgpu import check, or it passes `--no-gpu` and imports no old-stack GL symbol. The plugin `scummvm` is the one listed exception, per Open decision 3.
- [ ] **Step 2: Native and Node.**
  - `scripts/dev-shell.sh cargo test -p kgpu-stream -p kandelo-gpu-executor -p kandelo-gl -p kandelo-glsl -p runtime-core -p wasm-posix-shared -p wasm-posix-program-abi --target aarch64-apple-darwin`.
  - `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-*.test.ts test/dri-*.test.ts test/sdl2.test.ts test/{sway,cage,foot,gtk3,libkwl,wlterm}-smoke.test.ts test/love-audio.test.ts'`, once without and once with `KANDELO_TEST_KGPU_DISPLAY=1`.
  - The session and app vitest suites.
  - `scripts/dev-shell.sh bash scripts/check-abi-version.sh` and `scripts/dev-shell.sh cargo xtask dump-abi --check`: ABI 56 and the program digest unchanged.
- [ ] **Step 3: Browser,** on Firefox, WebKit and Chromium, one run at a time:
  - every `kgpu-*.spec.ts`;
  - `kandelo-kgpu-demos.spec.ts`;
  - `kandelo-{modeset,sdl2,freeciv,scummvm,scummvm-wayland,cage,sway,sfwbar,love,ffmpeg,memory-switch}.spec.ts`;
  - `activity-launcher.spec.ts`;
  - both shared-desktop configs.

  No `test.fail()` naming slice 7 remains (`git grep -n "slice 7" apps/browser-demos/test` lists none).
- [ ] **Step 4: Conformance,** through agent-job, Firefox, then WebKit, then Chromium:
  - dEQP-GLES2 `all` on windows, except `performance` beyond its five `#000` chunks;
  - the F13 set;
  - `functional.flush_finish`;
  - dEQP-EGL main families;
  - `functional.robustness.reset_context` last, in a fresh profile.

  Every new Fail against slice 6 is triaged. The new extensions' `capability.extensions` cases are expected to move.
- [ ] **Step 5: `./run.sh test browser-memory`** through agent-job, in a no-edit window. Its cycle now holds five display machines (J11).
- [ ] **Step 6: Manual check.** Run `./run.sh browser`. In Firefox, operate each program in the census table for a minute:
  - Sway: open three Foots, tile them, switch workspaces, run Freeciv inside it;
  - Cage;
  - ScummVM: play;
  - Freeciv: a local game;
  - SDL2, modeset, LÖVE and ffplay.

  Switch between them. Repeat briefly in WebKit and Chromium. Record what was seen.
- [ ] **Step 7: Docs.**
  - **Architecture.**
    - kgpu: the shipped programs on kgpu.
    - Desktops as display machines, and wlroots on kandelo-gl: the extensions, BGRA lowering and explicit sync.
    - KHR robustness, if adopted.
    - Replays.
    - Known gaps:
      - close "Moved programs draw only on a kgpu display machine"'s desktop paragraph;
      - update the GLSL E10/E11 sentence with what bring-up showed;
      - update "CPU-tier dma-buf EGLImages", "A Wayland resize mid-frame is dropped" and "Wayland windows need a config without alpha" with the evidence from J7 and J14;
      - add the SCUMM boundary (Open decision 3).
    - The Cage and Sway sections (Task 3).
  - **Browser support:** the engines each computer ran on, and the ScummVM and FFmpeg sections.
  - **Shared memory groups:** the desktops are display machines.
  - **Conformance:** the reruns and the R8/RG8 record.
  - **Package READMEs:** `cage`, `sway`, `love`, `ffmpeg`, `scummvm-static` and `kandelo-gl`.
  - **Design doc:** slice 7 as built, with J0–J14, deviations, and **the slice 8 input list**:
    - the old-stack test fixtures in `scripts/build-programs.sh`;
    - the link-only GL programs (labwc, wayland-demo, waybar, the gtk3 demos), which the sysroot switch relinks;
    - whether sfwbar and other GTK programs gain the kgpu import at that relink, and its size;
    - the wlroots `package.toml` comment;
    - the libc/glue items under Open decision 4;
    - the plugin `scummvm`'s fate;
    - `HOST_ADAPTER_VERSION` (Task 3 review I3): `origin/develop` published 44 for the process-shared POSIX requests (`b7a6e05586`), while this branch's 44 is develop's 42 plus the kgpu contracts, extended by T1's restart watch (`kernel_kgpu_watchdog` answering -2). At the batch merge the branch's kgpu line moves to the next number above develop's, and `abi/snapshot.json` is regenerated, so a kernel and host from the two trees fail the exact check. Merge-blocking.
- [ ] **Step 8: Commit** `Docs: Record the shipped GL programs on kgpu`. Push.
- [ ] **Step 9: PR text.** Update PR #1839's description (`## Why`, `## What changed`, `## Validation`) with a slice 7 section: what moved, the engines and bars, the measured account, what ran and what did not. Do not hard-wrap it, and do not credit AI tools.

## Open decisions

1. **Which programs get bring-up here (slice 6 Open decision 10).** Slice 8 removes the old stack, so a shipped GL program not moved here stops drawing at the switch.
   - **Question for the maintainer.**
   - *Default:* every GL program the shipped images launch gets kandelo-gl bring-up in this slice, from the census table:
     - **In:** Sway (with Foot), Cage, LÖVE (part of the browser-memory cycle), ffplay (the `ffplay` and `ffmpeg-video` profiles), and the four demos.
     - **sfwbar:** proven GL-free (Task 0 Step 3, Task 3).
     - **The plugin `scummvm`:** Open decision 3.
   - **No bring-up**, because no shipped image uses them; slice 8 relinks or deletes them:
     - not shipped: labwc (retired), wayland-demo, waybar, the gtk3 demos;
     - no GL: the retro emulators, dosbox-pure, tyrquake and fbdoom (`/dev/fb0`).
   - *Alternative:* accept and document the loss of some at slice 8. For LÖVE, this would also remove its step from the browser-memory cycle.
2. **`GL_KHR_robustness` for compositor recovery (J5).**
   - *Default:* expose it for ES 2.0 contexts in this slice. wlroots detects a lost context only through it, so without it a kgpu reset leaves Sway and Cage black until the computer restarts.
   - This revisits slice 5 Open decision 4: it adds `GL_CONTEXT_LOST_KHR` after a loss.
   - *Alternative:* keep EXT only, and document that desktops need a restart after a GPU reset.
3. **The plugin ScummVM engine and SCUMM imports on ordinary computers.** *Ruled 2026-12-03: alternative (a).* The plugin build cannot run in a group (side modules), so it cannot use kgpu.
   - *Default (b):* SCUMM games go to `scummvm-static` on kgpu display machines. On computers that are not display machines (Shell, DOS, retro) the drop is unavailable, with a reason that names the boundary, until slice 8 makes every machine a display machine. The plugin package stays unused in the image, and slice 8 decides its removal. The gap exists only on the integration branch, which merges after slice 8.
   - *Alternatives:*
     - (a) side-module support in memory groups, which is shared-memory platform work and needs its own plan;
     - (c) make the Shell, DOS and retro computers display machines in this slice, which takes G1's deletion half into slice 7.
4. **libc/glue changes (J7).** These are libwayland-egl's mid-frame resize deferral (slice 5 Open decision 7) and ARGB Wayland fronts for alpha window configs. `libc/glue` keys every package.
   - *Default:* none in this slice, unless Task 3's `tiled_sdl_client_resizes` or a target program shows the need. Then they are written and natively tested in this slice, and land in slice 8's world rebuild beside F16 and the sysroot switch, listed as slice 8 inputs.
   - *Alternative:* one world rebuild at the end of this slice for them, which keeps slice 8 a deletion at the cost of a second world rebuild.
5. **`EGL_EXT_device_*` if wlroots needs it.**
   - *Default:* not exposed, if Task 0 Step 1 confirms wlroots falls back to the GBM device fd for its renderer DRM fd and `linux-dmabuf` feedback.
   - If there is no fallback, expose a minimal set at the head of Task 1: `EGL_EXT_device_base`, `_query` and `_drm_render_node`, with one device for `/dev/dri/renderD128`.
6. **Where replays live (J8).**
   - *Default:* committed under `tests/graphics/replays/`, zstd-compressed, at most 4 MiB each and 32 MiB in all, with a manifest naming each program's digest and the versions, and one reviewed PNG per engine. They are frozen fixtures: their source is the recorded program, and they are verified against the manifest. A stream version bump requires re-recording in the bumping task.
   - *Alternatives:*
     - an artifact store outside git;
     - native call-log goldens only, which test no pixels.
7. **E10 and E11 refusals (J13).**
   - *Default:* keep both rules strict. A target program they refuse is brought to the maintainer with its shader pair.
   - *Alternative:* relax a mismatch to a link warning where GLSL ES 1.00 permits a diagnostic, matching Mesa, with a test.
8. **`GL_OES_required_internalformat` (Task 10).**
   - *Default:* not exposed in iteration 1, since no target program uses it. The six dEQP cases stay a documented disagreement.
   - *Alternative:* expose it, which makes sized internal formats legal in `glTexImage2D`, R8 and RG8 included.
9. **The baseline for the measured account (Task 14).**
   - *Default:* the merge base of this branch with `develop`, built as a partial image in a side worktree, so the comparison isolates the GPU stack.
   - *Alternative:* current `develop`, which mixes in other changes.
10. **Engine bars (J1).**
    - *Default:* each engine must meet J0 before the next round starts, and later rounds rerun earlier engines.
    - *Alternative:* run the three engines in parallel per program, which is faster but contrary to the design's order.
11. **The Freeciv canvas-fit case (Task 4).**
    - *Default:* drop the expectation that the canvas's box fits the mode's aspect, as a display-path retarget (J12), and keep the alignment checks in mode pixels.
    - *Alternative:* make the pane's canvas follow the mode's aspect, which is a UI change the H4 sink design does not need.

## Task 0 corrections (controller, 2026-12-02; findings in the slice 7 ledger)

These override the tasks above where they conflict.

1. **Task 1 adds `GL_OES_EGL_image_external`:** the extension string, the `GL_TEXTURE_EXTERNAL_OES` target, and `samplerExternalOES` in `crates/kandelo-glsl`.
   - wlroots loads `glEGLImageTargetTexture2DOES` only when the extension is advertised (gles2/renderer.c:580-584), and compiles its external shader fatally at startup.
   - Task 1 tests link wlroots' four shaders verbatim, and cover a 3-byte row at unpack alignment 4.
2. **Explicit sync runs on every frame** through the scene output's timelines, in both Sway and Cage. The explicit-sync tests run on Cage as well.
3. **J5 (GPU reset recovery) is Sway only.**
   - Cage 0.3.1 has no renderer-lost listener; record it as a documented boundary, not a case to pass.
   - `GL_KHR_robustness` must answer the reset-notification strategy query with LOSE_CONTEXT_ON_RESET.
   - Task 1 decides whether `glGetnUniformuivKHR` is exposed.
4. **The `--no-gpu` import check cannot tell old-stack GL from kgpu.** Task 15's `shipped_gl_programs_link_kandelo_gl` needs a discriminating check. The no-GL evidence for the retro emulators, dosbox-pure, tyrquake and fbdoom is their recipes, which have no SDL2 or EGL/GLES dependency.
5. **Review focus 1:**
   - SDL2 needs neither BGRA8888 nor unpack_subimage.
   - ScummVM switches to BGRA textures once BGRA8888 is advertised; test that path. (Corrected by Task 6: ScummVM detects the extension and offers BGRA8888 among its pixel formats, but it creates a `GL_BGRA` texture only for a BGRA32 surface, and no shipped engine or GUI surface is BGRA32, so the path is available and not taken.)
   - Nothing uses unpack_subimage.
6. **Task 5 (Freeciv):** the "bands" are one rectangle darkened by a factor of 0.80. It covers the middle third of the 852-px mode, from y≈220 to the bottom. Test first whether it appears on the old-stack baseline (Freeciv's own overlay) or only on kgpu (a blend or alpha defect). Screenshots are in `.context/s7t0/freeciv-shots/`.
7. **Task 8 (ffplay):** `SDL_CreateRenderer` recreates the window as a GL window, a path no slice 6 demo used. Test it.
8. **Task 10:** dEQP marks sized R8/RG8 valid under `GL_EXT_texture_rg` alone (glsFboCompletenessTests.cpp:120-123, 236-237), and `OES_required_internalformat` never gates them. The slice 6 ruling stands; Task 10 records it.
9. **Open decision 1:** sfwbar makes no GL call by source, since it uses no GtkGLArea and no `GDK_GL`. The Node run with a call counter is still owed, in Task 2.
10. **Baseline (Task 14):** merge base `1add59e3ea811293bdb8181a33878ec8f2164c60`. Re-derive it after fetching `origin/develop`.
11. **New task (maintainer ruling, 2026-12-02): exec admits a GL program into a memory group.** On a kgpu display machine, an ordinary process (the ordinary terminal) that execs a program with a grouped output that needs kgpu is moved into a new group by Rust's exec policy, so typing `freeciv` in the terminal works. Design it in runtime-core (who decides: Rust); hosts only transport. Covers Node and the browser.
