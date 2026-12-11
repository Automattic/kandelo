# Rust GPU slice 6: programs into the group (demos and conformance runner) — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The standalone Freeciv, ScummVM, SDL2 and modeset computers, and the kgpu conformance runner, launch with `executionBackend: "memory-group"` on kgpu display machines (slice 5 ruling G1). Their GL is `kandelo-gl`, linked through the normal package path as `-lEGL` and `-lGLESv2`, not the old `host_gl_*` stack. Each program builds, starts, creates its EGL display, context and window, and presents through the GPU worker's presenter on Firefox, WebKit and Chromium. Whether each one is usable is slice 7's question; this slice makes sure each one can start.

**Architecture:**
- **Linking.** A new library package, `kandelo-gl`, builds `crates/kandelo-gl` once and publishes it as `lib/libEGL.a` and `lib/libGLESv2.a`. A package that moves to the new stack depends on it, and links in a private sysroot where those two names are the Rust driver. The SDK sysroot does not change, so only the moved packages re-key. The sysroot switch stays in slice 8's world rebuild (ruling F16).
- **Grouped programs.** Each moved program declares a `shared_memory_from` output. The shell composer installs it at `/usr/libexec/kandelo/memory-group/<sha256>/program.wasm`, as it already does for Sway and Foot.
- **Display machines from the image.** A profile asks for a kgpu display machine with a new runtime feature, `kgpu-display`. The app grants the request only when it serves the executor and enables a memory group. It then builds `BrowserKernel` with `gpuExecutorUrl` and `gpuDisplay`, and the session attaches the kgpu display sink to the KMS pane's canvas in place of `kmsAttachCanvas`.
- **Runner.** `graphics-cts-kgpu` takes the driver from the `kandelo-gl` package and declares grouped outputs. The runner installs those outputs and launches them with `executionBackend: "memory-group"` on a display machine, instead of converting the program in the test harness.

**Tech stack:** package recipes (`package.toml`, `build.toml`, bash), `scripts/package-build-roots.sh`, the SDK (`wasm32posix-cc`, `wasm32posix-shared-memory`), `web-libs/kandelo-session`, `apps/browser-demos` (React, Vite), `host/src` (`BrowserKernel`, `NodeKernelHost`, `KgpuHost`), the shell image builder (`images/vfs/scripts`), Vitest, Playwright, and dEQP-GLES2 and dEQP-EGL with `--stack kgpu`.

**Spec:** `docs/plans/2026-11-27-rust-gpu-driver-design.md`. These sections apply:
- Constraints: "Moving programs into the group", "Graphics memory groups", "Fork-instrumented packages";
- "Programs outside the group", in Approaches considered and Non-goals;
- "Testing and acceptance";
- "Delivery slices" items 6 and 7, and the slice 3 (D1) and slice 5 as-built notes.

The slice 1–5 plans and ledgers hold rulings R1–R22, S1–S17b, E1–E13, F1–F19 and G0–G13. The current behavior is described by:
- `docs/architecture.md`, "Kernel GPU execution (kgpu)" and its Known gaps;
- `docs/shared-memory-groups.md`, "Ordinary shell image integration" and "Shell desktops and partial development images";
- `docs/graphics/kgpu-conformance.md`;
- `docs/program-extensions.md`, "GPU command submission".

## Rulings carried into this slice

- **G1 stays a per-machine choice made at construction.** A kgpu display machine refuses old-stack GL with `ENODEV` and one diagnostic. Every other machine keeps the old GPU tier. Slice 8 makes every machine a display machine and deletes the choice (slice 5 Open decision 1).
- **F16 and the slice-8 version batch stay in slice 8.** These wait for slice 8's world rebuild, and this slice edits none of them:
  - the kandelo-cc freshness stamp;
  - the `kgpu_v2::ERRORS` additions (`EINTR`, `EIO`, `ENOENT`, `EPERM`, `EMFILE`);
  - v2 in `libc/glue/kandelo-link-imports.txt`;
  - the removal of `kandelo.kgpu.v1` and `<kandelo/kgpu.h>`;
  - the non-blocking-submit flag (slice review I2).

  Nothing in this slice edits `libc/`, `crates/program-abi`, the musl overlay or the SDK sysroot.
- **A live GPU worker needs a memory-group program** (Known gap; slice 5 ledger, Ruling OD3 notes). The `dri-kms-*` programs on a display machine keep the device down. This slice closes the gap (Task 7).
- **A device kept down needs the embedder** (Known gap). No shipped page calls `restartGpu()`. This slice ships the first page that runs kgpu, so it closes the gap (Task 5, ruling H9).
- **WebKit flake, unexplained** (slice 5 ledger, review-fix batch). Under load (about 6–7), `kgpu-gl-image` and `kms_dumb_presents_through_the_sink` stalled at their 120 s timeout once. The next ten repeats and a full rerun passed. This slice puts the GPU worker in front of WebKit users, so it is reproduced first (Task 8).
- **WebKit blank page at a machine switch** (slice 5 ledger, browser-memory triage). It happened once in two runs: the graceful kernel-worker detach timed out, so storage quiescence was refused. The cause is unknown, and known JSC entries are suspected. WebKit group defects are slice 7's work. This slice records each occurrence it meets (Task 8).
- **Left with slice 7:** the E10 and E11 link-rule refusals, CPU-tier dma-buf EGLImages (slice 5 Open decision 5), the dropped mid-frame Wayland resize (Open decision 7), FBO flips sharing a run with a pre-flushed stream (Task 10 review M6, the wlroots pattern), and alpha configs on Wayland windows.
- **wasm32 only, browser-first.** Node keeps the null backend. With an embedder-supplied WebGL 2 factory, which in tests is the WebGL 2 double, Node runs the same driver.
- **Repository rules.**
  - Every build and test goes through `scripts/dev-shell.sh`.
  - One vitest or Playwright run at a time. Runs over 10 minutes go through `scripts/agent-job start`. A subagent does not wait on whole-tree builds.
  - Never `git stash`, `git reset --hard` or `git checkout -- <path>`. Stage explicit paths.
  - Commit titles are `Area: Purpose`, with bodies wrapped at 72 columns. Push after every task step that commits.
  - Host target triple: `aarch64-apple-darwin`.
  - **Builds.** Package work uses `./run.sh partial shell <pkgs>`. Before building, announce the image and packages, and that the maintainer can ask for a full build. One rebuild at a time. Check `df` first, and stop if less than 5 GiB is free.
  - **No edits in the worktree while a long build or suite runs.** In slice 5 a world build failed after sources changed under it (ledger: browser-memory job `s5t9`). Code written meanwhile goes in a separate worktree under `.scratch/` and is cherry-picked afterwards.

## Scope decisions for this slice (H0–H12)

- **H0. Where slice 6 ends and slice 7 begins.** The design lists "programs into the group" (6) and "bring-up … in Firefox, then WebKit (including group defects found there), then Chromium" (7). The line between them:
  - **Slice 6 moves a program.** A moved program:
    - links `kandelo-gl` through its package;
    - has a grouped output installed in the shell image;
    - boots as a grouped kgpu display machine, both from its profile and from its dock actions;
    - creates its EGL display, context and window surface;
    - presents frames through the executor's presenter, so the present count rises and the sink canvas is not uniformly black;
    - takes one input event, which the program visibly acts on;
    - retires its GPU worker when the machine is replaced.
  - **Slice 6 fixes**, on any engine, every defect that stops a moved program before its first presented frame: link, EGL initialization, config choice, surface creation, or the first swap. It also fixes every defect in what this slice adds: the package, the helper, the session, the app, the image metadata and the runner.
  - **Slice 7 records, and does not fix, everything else**, each with a program, engine and symptom:
    - rendering errors after the first frame, input and interaction defects, stalls, performance;
    - WebKit group defects beyond startup;
    - any program running inside a desktop;
    - Sway, Cage and Foot on kgpu, including making the desktop profiles display machines;
    - the measured Sway+Foot account;
    - the regression replays (Open decision 9).
  - **Engines.** Open decision 3 sets the per-engine bar.
- **H1. Link through a `kandelo-gl` package and a private sysroot.**
  - **The package.** `packages/registry/kandelo-gl` (kind `library`, wasm32) runs `crates/kandelo-gl/build-archive.sh --out`. It publishes the archive under both names, `lib/libEGL.a` and `lib/libGLESv2.a`.
    - lld adds each archive's symbols as lazy symbols, and the first archive that names a symbol keeps it. So a program that links both names takes every member from one copy (tested).
    - Its `build.toml` inputs are those of `graphics-cts-kgpu`'s driver build: `cargo:kandelo-gl`, `build-archive.sh`, the target spec, the root `Cargo.toml` and `Cargo.lock`.
  - **The helper.** A new `kandelo_package_use_kandelo_gl LABEL [DEP...]` in `scripts/package-build-roots.sh`:
    - prepares the recipe's private sysroot (`kandelo_package_prepare_private_sysroot`);
    - removes the old-stack `libEGL.a` and `libGLESv2.a` from it;
    - installs the package's two archives in their place;
    - exports `WASM_POSIX_SYSROOT`.

    `egl.pc`, `glesv2.pc`, `sdl2.pc`, `-lEGL`, `-lGLESv2` and the Khronos headers stay unchanged, so recipes keep their ordinary link lines.
  - **The import check.** `graphics-cts-kgpu`'s inline check moves to `scripts/check-kgpu-gl-imports.py`, and every moved GL program runs it. A program passes only if:
    - its one kgpu import is `kandelo.kgpu.v2.__kandelo_kgpu_v2`;
    - no import names GL or EGL;
    - any other module is a registered non-kgpu program extension.
  - **What re-keys.** Only the packages that depend on `kandelo-gl` re-key: `modeset`, `sdl2-demo`, `freeciv` (and through it `freeciv-browser-bundle`), `scummvm-static` and `graphics-cts-kgpu`. The `sdl2` library does not change, because it links no GL. Its `.pc` only names `-lEGL -lGLESv2` for its consumers.
- **H2. A moved package switches whole, with no old-stack variant beside it** (design anti-goal "Two models").
  - Every output of a moved package links only `kandelo-gl`.
  - **Its ordinary output loses GL outside a group.** kgpu answers `-95` there, and the driver fails `eglInitialize` or context creation with one diagnostic. That is the design's "programs outside the group" non-goal (iteration 1b), now visible to users.
  - **The same binary in an old-stack desktop.** A grouped Freeciv or `scummvm-static` inside Sway or Cage, which are not display machines until slice 7, gets old-stack GBM frames. The driver loses the context with its diagnostic: "a non-kgpu GBM frame loses the context". Open decision 1.
- **H3. A profile asks for a display machine through image metadata.** `DemoRuntimeFeature` gains `"kgpu-display"`.
  - **Validation.** It requires `"kms"` and `executionBackend: "memory-group"`, and it excludes `"kms-gl-scanout"`, which configures a presenter that a display machine does not have. Anything else is a validation error.
  - **The request is the image's; the grant is the embedder's**, like `executionBackend`. The app makes a display machine only when it serves the executor (H5) and enables a memory group. Otherwise the boot fails visibly: "this computer needs the kgpu GPU executor, which this deployment does not serve". No boot descriptor or URL can request it.
  - **The size wait.** The display-size wait that `kms-gl-scanout` boots perform applies to `kgpu-display` too, so the first mode the program sees is the pane's.
  - **Slice 8 deletes the feature,** together with G1. Open decision 2.
- **H4. Display attachment on a kgpu display machine.** `KernelHost.attachKmsDisplay(canvas, crtcId, opts)` handles the display machine itself:
  - It calls `attachKgpuDisplaySink(canvas, port)` once per canvas, memoized as now, and never `kmsAttachCanvas`. The canvas is not transferred: the sink draws ImageBitmaps with a `bitmaprenderer` context on the main thread.
  - It keeps the `ResizeObserver` path to `kmsSetDisplaySize`. `KgpuHost` forwards the size to the GPU worker (G2).
  - It mounts no cursor canvas, because the executor composites the cursor (slice 5 Task 8b).
  - It registers the pane's stats `SharedArrayBuffer` with `kmsAttachStats`. `KgpuHost` writes slots 0–4 and 7 of it, and presenter 4 is kgpu.
  - The Modeset pane's `RENDERER_LABELS` gains `4: "kgpu"`.
  - The sink receives ImageBitmaps only. No guest memory or `SharedArrayBuffer` view reaches the main thread.
- **H5. The deployment serves the executor.**
  - A new virtual module, `@kandelo-gpu-executor32-wasm` with capability `kandelo-gpu-executor32-wasm`, is declared in `browser-module-contract.mjs`.
  - It is resolved, scanned and deployed exactly as `@kandelo-image-module32-wasm` is, from the standalone resolver module `kandelo-gpu-executor` (`host/src/binary-resolver.ts`).
  - A build that cannot supply it fails, as one without the image module does.
- **H6. Launches on a display machine are grouped, and Activities do not cross machine kinds.**
  - **Grouped launches.** On a kgpu display machine every display-bound launch uses `memory-group`:
    - the boot command and the after-exit terminal;
    - dock actions;
    - an Activity;
    - a `kandelo-page-terminal --display` request.
  - **Revised as built.** Slice review I2 kept framebuffer launches ordinary. The maintainer's ruling of 2026-12-02, made at Task 9 after `find` failed with `ENOEXEC` in the ScummVM computer's terminal, makes every terminal on a display machine ordinary, including the one a user lands in after the boot program exits. The boot command and dock actions start grouped in their own right: the machine terminal's login shell is spawned grouped and execs the command, and the after-exit login is ordinary (`KernelHost.startMachineProgram`). A first version (`d778e40c50`) kept the machine terminal grouped throughout; the maintainer's point was the shell after the program quits, so it was redone. The driver's `EOPNOTSUPP` line names the dock and `kandelo-page-terminal --display=kms COMMAND`. Slice 7 lets an exec of a GL program join a group by itself.
  - **Activities on another kind of machine are unavailable**, with a reason that names the boundary and says that slice 8 removes it:
    - a `kgpu-display` profile's Activity in a computer that is not a display machine;
    - on a display machine, the Activity of a `kms` profile without `kgpu-display`, whose GL is the old stack and is refused there.
  - **Framebuffer (`/dev/fb0`) Activities stay available everywhere.** They use no GL. They are not tested on display machines in this slice, which the record states.
- **H7. The ScummVM computer runs `scummvm-static`.** Grouped `dlopen` fails, so the plugin build cannot run in a group (design: "Programs that load plugins must use a build without them").
  - The `scummvm` profile requires `scummvm-static`.
  - Its init, its wrapper, its freeware dock menu (`scummvm-static-play`) and the game-content importer's restart all use the static engine.
  - The plugin `scummvm` package stays an ordinary, old-stack program for ordinary terminals. No profile uses it. Its fate at the slice 8 switch is Open decision 10.
- **H8. The conformance runner uses the normal grouped path.**
  - **Package.** `graphics-cts-kgpu` depends on `kandelo-gl` instead of building the archive in its recipe. It declares `deqp-gles2-shared` and `deqp-egl-shared` (`shared_memory_from`, fork instrumentation disabled).
  - **Guest image.** `tests/graphics/cts-guest.ts` stops converting programs in the harness (`groupedProgram`). It writes the ordinary program at `/bin` and the packaged grouped output at `sharedMemoryProgramPath(sha256(ordinary))`.
  - **Launch.** Both runners (`graphics-cts-suite.run.ts`, and the bounded browser spec if it gains a kgpu stack) launch with `spawnFromVfs(…, { executionBackend: "memory-group" })`. The run fails if the launched process is not a group member: `getMemoryGroupUsage()` must show the participant.
  - **Every kgpu run is on a display machine:** `ctsNeedsKgpuDisplay` is `stack === "kgpu"`.
  - **dEQP-GLES2 surfaces.** On kgpu it moves from pbuffers to hidden GBM windows (Open decision 4).
  - **Unchanged.** The legacy stack is untouched until slice 8, and `--stack legacy` stays the default. kgpu stays browser-only: the design makes GL rendering on Node a non-goal.
- **H9. The device's state reaches the user.**
  - `KgpuHost` relays the state that Rust decided, one of `up`, `restarting` and `down`, to the embedder: `BrowserKernelOptions.onGpuDeviceState` and `NodeKernelHostOptions.onGpuDeviceState`, for parity. It comes from `kernel_kgpu_reset()`'s delay or -1, and from restart completion.
  - The session exposes it on `KernelHost` with `restartGpu()`.
  - While the device is down, the KMS pane shows "GPU stopped after repeated resets" and a Restart control that calls `restartGpu()`.
  - The policy stays in Rust; TypeScript reports it.
- **H10. DRI suites with a live GPU worker.**
  - `KANDELO_TEST_KGPU_DISPLAY=1` launches the `dri-kms-*` programs grouped, through the SDK translator (`sdk/bin/wasm32posix-shared-memory`) as test fixtures. On a Node display machine their vblanks then come from a live GPU worker over the null backend, not from the down-mode timer.
  - A program that uses old-stack GL (`dri-kms-gl-attach-ordering`) stays on an ordinary machine. On a display machine it is refused with `ENODEV`, and a test pins that refusal.
- **H11. Versions.**
  - **Unchanged:** `ABI_VERSION` 56 and the program digest. No program-ABI file is edited.
  - **`HOST_ADAPTER_VERSION`** changes only if a task changes the kernel Wasm boundary. Then it extends 44's history line, which is this branch's one bump, and does not bump again. The kernel worker's own messages to the main thread (H9) are not that boundary.
  - **`KGPU_STREAM_VERSION`** and the GPU-worker shell interface version change only if a task adds stream ops or worker messages. Each change is then one bump in that task, as in slice 5.
  - **Build revisions.** Every changed recipe or image metadata bumps its package's `build.toml` revision: `shell`, `modeset`, `sdl2-demo`, `freeciv`, `scummvm-static` and `graphics-cts-kgpu` (`docs/agent-guidance/browser-and-user.md`).
- **H12. Memory.**
  - **What a display machine adds:** the executor's 16 MiB declared ceiling (`GPU_EXECUTOR_RESERVATION_BYTES`), a WebGL 2 context in the GPU worker, and the sink's ImageBitmaps (at most one unacknowledged).
  - **On WebKit**, JSC charges declared ceilings at construction, and the app's group ceiling is already 8,192 pages.
  - **No production code checks a machine's declared reservation.** `declaredMachineReservationBytes` has no caller. This slice measures the footprint (Task 8) and adds no budget gate (Open decision 7).
  - **Retirement.** A machine switch must retire the GPU worker, its WebGL context, the session port and the sink. The browser-memory gate covers this, because its cycle's Freeciv step becomes a display machine.

## Global constraints

- **Clean room.** Never open `host/src/webgl/**`, `libc/glue/libglesv2_stub.c`, `libc/glue/libegl_stub.c` or `libc/glue/gl_abi.h`, and never follow an include of `gl_abi.h`.
  - Build scripts and `package.toml` files that name those libraries, such as `scripts/build-gles-stubs.sh`, may be read for what they install. Do not open the sources they compile.
  - Do not read the architecture doc's description of the old stack's internals.
- **The old stack is untouched.** These stay as they are:
  - `host/src/webgl`, the `host_gl_*` imports and the C GL and EGL libraries;
  - the SDK sysroot's `libEGL.a`, `libGLESv2.a`, `libgbm`, `libwayland-egl` and `libdrm`;
  - the kernel worker's presenters;
  - every package not named in H1, including the old-stack specs (`gles-*`, `webgl-*`), which slice 8 deletes.
- **Rust decides.** The restart policy, device state, retirement and every guest-visible GL behavior stay in Rust. TypeScript in this slice performs effects: it constructs machines, attaches sinks, serves bytes and shows state. The app's choice of display machine is embedder policy over image-declared requests, like the memory-group grant.
- **Never wait unless the GPU must answer**, and no hidden round trips. Any driver change in this slice keeps slice 5's native call-count tests.
- **Truthful failure.** A kgpu-linked program on a machine that cannot serve it fails with the driver's diagnostic. It never falls back, half renders, or has its test weakened. A demo spec's assertion is retargeted only where the display path itself changed: the renderer label, the canvas source, or the cursor plane.
- **Boot inputs are untrusted.** `kgpu-display` is validated like every demo field. The executor URL comes from the deployment, never from an image or URL.
- **Main-thread and persistent-realm memory rules.** The main thread never owns a VFS `SharedArrayBuffer`. Persistent realms never receive guest memory. The sink's input is ImageBitmaps only.

## Review focus

1. **A kgpu program where kgpu cannot serve it.** Each of these must end in one diagnostic and a nonzero exit or a lost context, never in a fallback, a hang or a blank success:
   - outside any group;
   - in a group on a machine that is not a display machine;
   - on a deployment without the executor.

   Pinned in Task 2a (`ordinary_output_fails_loudly`, `grouped_on_old_machine_loses_context`) and Task 3 (`display_request_without_executor_fails_boot`).
2. **Old-stack GL never reaches a display machine, and the app never offers it there.** Activities do not cross machine kinds, and every display-bound launch on a display machine is grouped. Pinned in Task 3 (`activities_respect_machine_kind`, `display_launches_are_grouped`).
3. **Display lifecycle in the main thread.**
   - The sink attaches once per canvas across pane remounts, as `kmsDisplayCanvas` promises.
   - A machine switch detaches it and closes its port.
   - No `SharedArrayBuffer` view or guest memory reaches the main thread.
   - The GPU worker is gone after the switch.

   Pinned in Task 3 (`sink_attached_once_per_canvas`) and Task 8 (the browser-memory probe).
4. **Cache keys.**
   - Only `kandelo-gl`'s dependents re-key, and the sysroot's input hash is unchanged.
   - The package's inputs cover the driver's whole cargo closure, so a stale archive cannot be served. This is the trap F16 recorded for kandelo-cc.

   Pinned in Task 1 (`sysroot_key_unchanged`, `driver_edit_rekeys_dependents_only`).
5. **The runner cannot silently run the ordinary program.** The executable the runner launches is the packaged grouped output, addressed by the ordinary program's digest, and the run checks group membership. Pinned in Task 6.
6. **Retargeted specs keep their meaning.** Every changed assertion in an existing demo spec names the display-path fact it replaces. Failures after the first frame are recorded for slice 7, not hidden.

---

### Task 0: Census of symbols, configs and launch paths (no commit)

A read-mostly census, so the later tasks know what a moved program will ask of the driver and of the app.

**Files:**
- Record: the slice ledger (`.superpowers/sdd/2026-12-01-rust-gpu-slice6-plan/progress.md`) and `.scratch/s6-census-<run>/` (disposable).

- [ ] **Step 1: Link-time names.**
  - List the undefined `egl*` and `gl*` symbols of `libSDL2.a` (the `sdl2` package output), `programs/modeset.c`, `programs/sdl2/*.c`, the Freeciv client objects and the ScummVM objects, with `llvm-nm -u` through `scripts/dev-shell.sh`.
  - Diff them against `llvm-nm --defined-only local-binaries/libkandelo_gl.a`.
  - A name the driver lacks becomes a link failure in Task 2. Record each one.
- [ ] **Step 2: Run-time names.**
  - List the names ScummVM's OpenGL backend and SDL's renderer request through `SDL_GL_GetProcAddress` or `eglGetProcAddress`. Compare them with the driver's procedure table.
  - An unknown name returns NULL at run time, not a link error. Record each one with what the program does on NULL.
- [ ] **Step 3: Configs.** Record what SDL's KMSDRM backend asks of EGL:
  - `EGL_NATIVE_VISUAL_ID`, and whether it matches `GBM_FORMAT_ARGB8888` or `XRGB8888`;
  - alpha, depth and stencil sizes;
  - `EGL_SURFACE_TYPE`.

  Compare them with kandelo-gl's six GBM configs (slice 5 Task 9). Record any request that no config satisfies.
- [ ] **Step 4: Launch paths.** List every app path that starts a display-bound command:
  - boot `shellCommand` and after-exit terminals;
  - dock `restart` actions and menus;
  - Activities (`image-activities.ts`, `App.tsx`);
  - terminal requests (`terminal-request.ts`, `kandelo-page-terminal --display`);
  - exchange handlers that type a command (`game-import`, `scummvm-play`).

  Note the `executionBackend` each one uses today.
- [ ] **Step 5: Tests that run the moved binaries.** Run `git grep -n 'modeset.wasm\|sdl2.wasm\|freeciv\|scummvm-static' -- host/test apps/browser-demos/test tests`. Today these include `host/test/dri-modeset.test.ts`, `host/test/sdl2.test.ts`, the four `kandelo-*` demo specs, `kandelo-memory-switch`, `canonical-shared-desktop` and `kandelo-scummvm-wayland`.
- [ ] **Step 6: No commit.** Append the census to the ledger.
  - A missing link-time name, or an unsatisfiable config, is a driver gap. It becomes a step at the head of Task 2a with a native test. It is not a reason to keep the old stack.

### Task 1: The `kandelo-gl` package, the link helper and the shared import check (H1)

**Files:**
- Create: `packages/registry/kandelo-gl/{package.toml,build.toml,build-kandelo-gl.sh,README.md}` and `scripts/check-kgpu-gl-imports.py`.
- Modify:
  - `scripts/package-build-roots.sh` (`kandelo_package_use_kandelo_gl`);
  - `packages/registry/graphics-cts-kgpu/{package.toml,build.toml,build-graphics-cts-kgpu.sh,README.md}`: depend on `kandelo-gl`, drop the in-recipe cargo build and its `cargo`/`rustc` host tools, and call the helper and the shared check.
- Modify docs:
  - `docs/porting-guide.md`: a short "GL on the integration branch" note, which slice 8 replaces;
  - `docs/architecture.md`, the Known gaps "Not in the sysroot" entry: programs reach the driver through the `kandelo-gl` package, and slice 8 moves it into the sysroot.
- Test: `host/test/kgpu-gl-link.test.ts` (extend), and `tests/package-system/` for the cache-key cases.

**Interfaces:**
- **`package.toml`:**

```toml
kind = "library"
name = "kandelo-gl"
version = "0.1.0"
kernel_abi = 56
arches = ["wasm32"]
depends_on = []
[outputs]
libs = ["lib/libEGL.a", "lib/libGLESv2.a"]
```

- **`build.toml` inputs:** `packages/registry/kandelo-gl`, `cargo:kandelo-gl`, `crates/kandelo-gl/build-archive.sh`, `sdk/rust/wasm32-unknown-kandelo.json`, `Cargo.toml` and `Cargo.lock`.
- **The helper:**

```bash
# Prepare LABEL's private sysroot (with DEP... as kandelo_package_prepare_private_sysroot
# takes them), replace the old-stack libEGL.a/libGLESv2.a with kandelo-gl's, and export
# WASM_POSIX_SYSROOT. Needs WASM_POSIX_DEP_KANDELO_GL_DIR (the recipe depends on kandelo-gl).
kandelo_package_use_kandelo_gl LABEL [DEP...]
```

- **The check:** `scripts/check-kgpu-gl-imports.py PROGRAM.wasm` exits 0 if and only if H1's rule holds, and prints a one-line verdict. With `--no-gpu`, it requires that the program has no kgpu import at all (used for `freeciv-server`).

- [ ] **Step 1: Write the failing tests.**
  - `links_once_with_both_names`: a C program that calls `eglInitialize` and `glClear`, linked with `-lGLESv2 -lEGL` and with `-lEGL -lGLESv2` against the package output. Each link succeeds, with no duplicate-symbol diagnostic, and the module's code size matches a link with the archive named once.
  - `helper_removes_old_stack_archives`: after the helper runs, the private sysroot's `libEGL.a` is byte-identical to the package's, and the SDK sysroot's own archive is unchanged.
  - `import_check_refuses` (four fixture modules): an import of `kandelo.kgpu.v1`, a GL-named `env` import, an unregistered module, and a GL program with no kgpu import. Each one is refused with a message naming it.
  - `sysroot_key_unchanged`: the SDK sysroot's input digest (`build_deps.rs`) is the same before and after this task.
  - `driver_edit_rekeys_dependents_only`: a whitespace edit in `crates/kandelo-gl/src` changes the cache keys of `kandelo-gl` and `graphics-cts-kgpu`, and leaves `sdl2`, `sway` and `foot` unchanged. Measure it with the resolver's key printer; do not build.
- [ ] **Step 2: Run them and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run.**
  - The tests above.
  - Resolve `kandelo-gl` through the normal resolver, as `build-programs.sh` resolves libudev-zero: `scripts/dev-shell.sh cargo run -p xtask --target aarch64-apple-darwin --quiet -- build-deps path kandelo-gl`.
  - Rebuild `graphics-cts-kgpu` (`cargo xtask bootstrap graphics-cts-kgpu`, the path slice 5 accepted). Both import checks pass.
  - Rerun the Firefox dEQP-GLES2 smoke (the 411 statuses of slice 5 Task 7) and dEQP-EGL `functional.image` on Firefox. Both must match slice 5 exactly, because the archive's bytes are unchanged.
- [ ] **Step 5: Commit** `Packages: Build kandelo-gl once and link it through a private sysroot`. The body names H1 and states that the sysroot is unchanged.

### Task 2a: modeset and the SDL2 playground on kandelo-gl, grouped, with Node parity (H1, H2)

**Files:**
- Modify:
  - `packages/registry/modeset/{package.toml,build.toml,build-modeset.sh}`: depend on `kandelo-gl`; add the `modeset-shared` output (`shared_memory_from = "modeset"`, fork instrumentation disabled); call the helper and the check.
  - `packages/registry/sdl2-demo/{package.toml,build.toml,build-sdl2-demo.sh}`: the same, with `sdl2-shared`.
  - `host/test/dri-modeset.test.ts` and `host/test/sdl2.test.ts`: they run the package binaries, which are now kgpu-only, so they move to grouped launches on a Node display machine.
- Create:
  - `host/test/kgpu-demos.test.ts`;
  - `docs/measurements/2026-12-01-kgpu-program-size.md`: each moved binary's size and its gzip size, before and after (design risk "Library size").

**Interfaces:**
- **Node display machine with a renderer.** `NodeKernelHost({ experimentalMemoryGroup, kgpuDisplay: {}, kgpuWebGL2Factory })`. The WebGL 2 double is the factory, as `host/test/kgpu-host.test.ts` uses it.
- **Grouped launch.** The guest image holds the ordinary binary at its path and the grouped output at `sharedMemoryProgramPath(sha256(ordinary))` (`host/src/shared-memory-program.ts`). The test launches with `spawnFromVfs(path, argv, { executionBackend: "memory-group" })`.

- [ ] **Step 1: Write the failing tests** (`kgpu-demos.test.ts`, Node):
  - `modeset_presents_on_kgpu_display`: grouped `modeset` on a display machine.
    - At least 30 flip events arrive from the GPU worker's vblanks (`KgpuHost` stats slot 7 = 4).
    - The double records draws into a kgpu BO that a display record scans out.
    - After SIGTERM it exits, `devicePinnedFrames` is 0, and the GPU worker is stopped at machine destroy.
  - `sdl2_first_swap_and_escape`: grouped `sdl2` reaches its first `eglSwapBuffers`. An injected ESC (evdev) exits it with status 0.
  - `ordinary_output_fails_loudly`: ordinary `modeset` outside a group exits nonzero, and its stderr carries the driver's diagnostic for `-95` (kgpu outside a group).
  - `grouped_on_old_machine_loses_context`: grouped `modeset` on a group machine without `kgpuDisplay` loses its context at the first frame, with the "non-kgpu GBM frame" diagnostic, and exits.
  - Rewrite `dri-modeset.test.ts` and `sdl2.test.ts` to these launches. Keep each test's existing assertions about KMS and input behavior unchanged.
- [ ] **Step 2: Run them and confirm they fail.**
- [ ] **Step 3: Implement.** Build with `./run.sh partial shell modeset sdl2-demo`, after announcing the image and packages. Run the import check on both binaries.
- [ ] **Step 4: Run.**
  - `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-demos.test.ts test/dri-modeset.test.ts test/sdl2.test.ts'`
  - `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-*.test.ts'`, which must show no regression.
  - Record the sizes.
- [ ] **Step 5: Commit** `Demos: Link modeset and the SDL2 playground to kandelo-gl`. Push.

### Task 2b: Freeciv and scummvm-static on kandelo-gl (H1, H2, H7)

The long builds: Freeciv uses meson, and `scummvm-static` builds C++ engines. Run each through agent-job, one at a time, and keep the tree unedited while each runs.

**Files:**
- Modify:
  - `packages/registry/freeciv/{package.toml,build.toml,build-freeciv.sh,README.md}`. The recipe already prepares a private sysroot, which becomes `kandelo_package_use_kandelo_gl freeciv libcxx`. The client must pass the check; the server must pass `--no-gpu`.
  - `packages/registry/scummvm-static/{package.toml,build.toml,build-scummvm-static.sh,README.md}`. The helper runs in this wrapper, before it sources `../scummvm/build-scummvm.sh`, which already honors an incoming `WASM_POSIX_SYSROOT`. Do not edit `build-scummvm.sh`: it is an input of the plugin `scummvm` package, which must not re-key.
- Annotate, per Open decision 1, the desktop cases from Task 0 Step 5 that now lose the context. Today these are `trusted-scummvm.check.ts` (`scummvm-static-play` in the canonical shared desktop config) and `kandelo-scummvm-wayland.spec.ts`, plus any Freeciv-in-desktop case the census finds. Mark each `test.fail()` with a reason naming slice 7, so an unexpected pass is reported.

- [ ] **Step 1: Write the failing checks.**
  - The import checks.
  - `scummvm_key_unchanged`: the plugin `scummvm` package's cache key is the same before and after.
- [ ] **Step 2: Build** `./run.sh partial shell freeciv-browser-bundle scummvm-static` through agent-job.
- [ ] **Step 3: Node, bounded.** Freeciv and ScummVM are too large to drive on the WebGL 2 double in a useful time. Run each grouped on a Node display machine only up to its first `eglSwapBuffers`, observed in the double, then SIGTERM. If a program cannot get there on Node, for want of a display mode or fonts, record why. Its browser check is Task 4.
- [ ] **Step 4: Run.** The checks; `host/test/kgpu-*.test.ts`; record the sizes in the Task 2a note.
- [ ] **Step 5: Commit** `Demos: Link Freeciv and scummvm-static to kandelo-gl`. The body states the desktop consequence from H2. Push.

### Task 3: Executor delivery and display machines in the session and app (H3–H6)

**Files:**
- Modify:
  - `apps/browser-demos/browser-module-contract.mjs`, `vite-binary-resolution.ts`, the browser input scanner, and the Pages deployment step that lists browser artifacts. Find each where `@kandelo-image-module32-wasm` appears (`git grep`) (H5).
  - `web-libs/kandelo-session/src/demo-config.ts`: the `kgpu-display` feature and its validation (H3).
  - `web-libs/kandelo-session/src/kernel-host.ts`: `KernelHost.kmsDisplayKind(): "kgpu" | "kms" | null`, the `attachKmsDisplay` sink path, and `kmsAttachStats` (H4).
  - `web-libs/kandelo-session/src/image-activities.ts` and `terminal-request.ts`: availability and grouped launches (H6).
  - `apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts`: the display machine, the executor URL and the size wait.
  - `apps/browser-demos/pages/kandelo/panes/Modeset.tsx`: label 4, no cursor canvas on kgpu machines, and the present count from stats slot 7.
  - `apps/browser-demos/pages/kandelo/app/App.tsx`: Activity launches.
- Test:
  - `web-libs/kandelo-session/test/{image-activities,kandelo-session,demo-dock-action}.test.ts`;
  - a new `web-libs/kandelo-session/test/kgpu-display.test.ts`;
  - `apps/browser-demos/typecheck.test.ts`.

**Interfaces:**

```ts
// demo-config.ts
export type DemoRuntimeFeature = "framebuffer" | "kms" | "kms-gl-scanout" | "kgpu-display" | "evdev-input" | "clipboard";
// kernel-host.ts (KernelHost)
kmsDisplayKind(): "kgpu" | "kms" | null;   // null: no KMS display on this machine
```

- `live-setup.ts` builds the kernel like this when the profile asks for `kgpu-display` and the host grants it:

```ts
const channel = new MessageChannel();
new BrowserKernel({ ...common, experimentalMemoryGroup, gpuExecutorUrl, gpuDisplay: { port: channel.port1 } });
// port2 goes to the session; attachKmsDisplay hands it to attachKgpuDisplaySink.
```

- [ ] **Step 1: Write the failing tests.**
  - `kgpu_display_feature_validation`: the feature is accepted with `kms` and `memory-group`. It is refused without either, and refused with `kms-gl-scanout`.
  - `display_request_without_executor_fails_boot`: a profile asks for `kgpu-display` while the host serves no executor. The boot fails with H3's message, and no kernel is constructed.
  - `sink_attached_once_per_canvas`: on a kgpu machine, `attachKmsDisplay` calls the sink once across two mounts (StrictMode). It never calls `kmsAttachCanvas` or `transferControlToOffscreen`. Its `ResizeObserver` forwards sizes to `kmsSetDisplaySize`, and `close()` then a fresh kernel detaches the sink and closes the port.
  - `activities_respect_machine_kind`: both directions of H6, each with its reason text.
  - `display_launches_are_grouped`: the boot command, the after-exit terminal, a dock restart and a `--display` terminal request on a display machine all start with `memory-group`.
  - `renderer_label_kgpu`: the Modeset pane shows `kgpu` for presenter 4.
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the session and app vitest suites and the app typecheck (PASS). Run `vite build` for the app and confirm that the executor is in the build output's asset list.
- [ ] **Step 5: Commit** `Session: Make kgpu display machines from image metadata`. Push.

### Task 4: The four profiles become grouped kgpu display machines (H3, H6, H7)

**Files:**
- Modify:
  - `packages/registry/shell/source-rootfs-shell-demo-profiles.json`: `freeciv`, `scummvm` and `modeset` get `executionBackend: "memory-group"` and `kgpu-display`, and lose `kms-gl-scanout`. `scummvm` requires `scummvm-static`, and its init and dock menu use the static engine.
  - `packages/registry/shell/source-rootfs-shell-demo.json`: the same for `sdl2`.
  - `packages/registry/shell/build.toml`: revision bump.
  - `images/vfs/scripts/build-source-rootfs-shell-image.ts`: `SOURCE_ROOTFS_DEMO_COMMANDS` backends, and the ScummVM wrapper's engine for the standalone computer.
  - `images/vfs/scripts/scummvm-play-script.ts`: the static engine.
  - The specs `apps/browser-demos/test/{kandelo-modeset,kandelo-sdl2,kandelo-freeciv,kandelo-scummvm}.spec.ts`. Change only display-path facts: the renderer label, the canvas that carries pixels (the sink canvas), and the absence of a cursor plane.
- Create:
  - `apps/browser-demos/test/kandelo-kgpu-demos.spec.ts`: H0's smoke for each of the four profiles;
  - `docs/measurements/2026-12-01-kgpu-demos-smoke.md`.

- [ ] **Step 1: Write the failing spec** `kandelo-kgpu-demos.spec.ts`. For each profile, `gotoMachine(page, id)`, then:
  - the surface controls show `kgpu`;
  - `data-kms-present-count` rises by at least 30 within 30 s of the first frame;
  - the sink canvas, drawn into a 2D canvas, is not uniformly one color;
  - one input reaches the program: ESC quits `sdl2`; a pointer drag changes `modeset`'s pixels, as `kandelo-modeset.spec.ts` measures; a key opens a dialog in Freeciv's client; a click in ScummVM's launcher changes its pixels;
  - `getMemoryGroupUsage()` shows the program among the participants;
  - switching to the `shell` profile leaves no GPU worker (the Task 8 probe; until Task 8, the absence of the worker's console tag);
  - no console errors and no page errors.
- [ ] **Step 2: Build.**
  - `./run.sh partial shell kandelo-gl modeset sdl2-demo freeciv-browser-bundle scummvm-static curl unzip python-browser-bundle sysklogd`, through agent-job.
  - Before building, announce the image and package list, and that the maintainer can ask for a full build.
  - Then `./run.sh browser --partial`.
- [ ] **Step 3: Run the smoke** on Firefox, then WebKit, then Chromium, one run at a time.
- [ ] **Step 4: Run the four existing demo specs** on three engines. Triage every failure under H0:
  - fixed here, with a test at the failing layer, if it is before the first frame or in this slice's code;
  - otherwise recorded in the smoke note's slice 7 table, with program, engine, case and symptom.
- [ ] **Step 5: Commit** `Images: Run the Freeciv, ScummVM, SDL2 and modeset computers on kgpu`. The body names H7 and the partial image. Push.

### Task 5: Device state and restart in the app (H9)

**Files:**
- Modify:
  - `host/src/kgpu/kgpu-host.ts` and `host/src/kernel-worker.ts`: emit the state;
  - `host/src/browser-kernel-host.ts` and `browser-kernel-protocol.ts`, and `host/src/node-kernel-host.ts` and `node-kernel-protocol.ts`, for parity;
  - `web-libs/kandelo-session/src/kernel-host.ts`;
  - `apps/browser-demos/pages/kandelo/panes/Modeset.tsx`.
- Modify docs: `docs/architecture.md`, the Known gaps "A device kept down needs the embedder" entry, which is removed and recorded as closed.
- Test: `host/test/kgpu-host-lifecycle.test.ts`, `web-libs/kandelo-session/test/kgpu-display.test.ts`, `apps/browser-demos/test/kgpu-reset.spec.ts`.

**Interfaces:**

```ts
type GpuDeviceState = { state: "up" | "restarting" | "down"; resets: number };
onGpuDeviceState?: (state: GpuDeviceState) => void;   // BrowserKernelOptions and NodeKernelHostOptions
```

- `restarting` carries the delay that Rust returned. `down` means `kernel_kgpu_reset()` returned -1.

- [ ] **Step 1: Write the failing tests.**
  - `device_state_follows_rust_policy` (Node, test hooks): three losses in 60 s give `restarting` then `up` three times. The fourth gives `down`. `restartGpu()` gives `up`.
  - `pane_shows_down_and_restarts` (session vitest, mocked `KernelHost`): the down text and the Restart control call `restartGpu()`.
  - `kgpu-reset.spec.ts` on three engines: the embedder receives the same sequence through `onGpuDeviceState`.
- [ ] **Step 2: Run and confirm they fail.** **Step 3: Implement.** **Step 4: Run** (PASS on Node and three engines).
- [ ] **Step 5: Commit** `GPU: Report the kgpu device state to the embedder`. Push.

### Task 6: The conformance runner on the normal grouped path (H8)

**Files:**
- Modify:
  - `packages/registry/graphics-cts-kgpu/{package.toml,build.toml,README.md}`: the two `*-shared` outputs;
  - `tests/graphics/{cts-guest.ts,cts-plan.mjs}`;
  - `apps/browser-demos/test/graphics-cts-suite.run.ts`;
  - `scripts/run-graphics-cts.sh` (usage text);
  - `packages/registry/graphics-cts-kgpu/src/tcuKandeloSurfacelessPlatform.cpp`, only if GLES2 on GBM windows needs a factory change. The GBM display and window factories exist since slice 5 Task 11.
- Modify docs: `docs/graphics/kgpu-conformance.md` (method).
- Test: `tests/graphics/*.test.*` for `cts-guest`, and runner self-checks.

**Interfaces:**
- `ctsArguments("gles2", "kgpu")` becomes:

  ```
  deqp-gles2 … --deqp-egl-display-type=gbm --deqp-egl-window-type=gbm --deqp-surface-type=window --deqp-visibility=hidden --deqp-gl-config-name=<GBM d24s8 window config>
  ```

  Step 1 confirms the config name from the driver's GBM configs.
- `KANDELO_CTS_KGPU_SURFACE=pbuffer` keeps the slice 5 GLES2 arguments, for comparison runs (Open decision 4).

- [ ] **Step 1: Write the failing tests.**
  - `guest_image_has_packaged_alternative`: the image holds the ordinary program at `/bin/deqp-*` and the packaged grouped output at its digest path, and no harness conversion runs.
  - `run_refuses_ungrouped_launch`: a run whose spawned process is not a group participant fails as an infrastructure error.
  - `gles2_kgpu_on_display_machine`: the plan for `gles2 --stack kgpu` needs a display machine.
- [ ] **Step 2: Run and confirm they fail.** **Step 3: Implement.** Rebuild `graphics-cts-kgpu` (`cargo xtask bootstrap`).
- [ ] **Step 4: Run** through agent-job:
  - the Firefox GLES2 smoke chunks with windows;
  - dEQP-EGL main families on Firefox, which must equal slice 5's P552 F10 NS1046 QW1.

  Triage each GLES2 difference between windows and pbuffers:
  - a flip-lowering defect (G9) is fixed in the driver with a native test;
  - a default-framebuffer config difference is recorded.

  The three-engine full runs are Task 9.
- [ ] **Step 5: Commit** `Tests: Run kgpu dEQP from its packaged grouped executables`. Push.

### Task 7: DRI suites with a live GPU worker (H10)

**Files:**
- Modify: `host/test/centralized-test-helper.ts` (grouped fixture conversion and launch under `KANDELO_TEST_KGPU_DISPLAY=1`), and the `host/test/dri-kms-{cursor,gamma-vblank,modes,pageflip,registry,stats-sab}.test.ts` cases that assert the vblank source.
- Modify docs: `docs/architecture.md`, Known gaps "A live GPU worker needs a memory-group program", which is closed.

- [ ] **Step 1: Write the failing test** `vblanks_from_live_gpu_worker`. Under the switch, a pageflip program's flips are paced by GPU-worker vblank completions, not by the down-mode timer.
  - Assert the source the kernel latched.
  - Assert the rate: median 16.7 ± 0.5 ms, as slice 5 D3 measures it.
- [ ] **Step 2: Run and confirm it fails.** **Step 3: Implement.**
- [ ] **Step 4: Run.**
  - The `dri-kms-*` files with and without `KANDELO_TEST_KGPU_DISPLAY=1` (PASS, unchanged without it).
  - `dri-kms-gl-attach-ordering` under the switch: it is refused with `ENODEV`, as G1 requires.
- [ ] **Step 5: Commit** `Tests: Run the KMS suites against a live GPU worker`. Push.

### Task 8: WebKit lifecycle and the memory gate (H12)

**Files:**
- Modify: `apps/browser-demos/test/kandelo-memory-switch.spec.ts` (the Freeciv step asserts `kgpu`), and the browser-memory boundary probe under `apps/browser-demos/test/support/`, which counts live GPU workers and their WebGL contexts at each switch.
- Create: `docs/measurements/2026-12-01-kgpu-display-memory.md`.

- [ ] **Step 1: The carried WebKit stall.**
  - Run `kgpu-gl-image.spec.ts` and `kgpu-kms.spec.ts` on WebKit with `--repeat-each 10`, under the same load as slice 5 (a parallel `cargo build`).
  - If either stalls, debug it (superpowers:systematic-debugging) to a root cause before Step 3. Fix it at its layer if it is in kgpu code. If it is an engine defect, record it under the runtime-workaround rules, with "suspected" until a standalone reproduction exists.
- [ ] **Step 2: Write the failing probe check.** After each switch away from Freeciv, zero GPU workers are alive and no WebGL context is held by a kgpu worker.
- [ ] **Step 3: Run** `kandelo-memory-switch.spec.ts` alone, on Chromium, Firefox and WebKit, with the constrained profile. Record for each engine:
  - pass or fail;
  - the Freeciv step's present count;
  - whether the GPU worker retired at each switch;
  - any occurrence of the WebKit blank-page detach timeout or of a known JSC entry (`JSC-GROUP-MUTEX-STORE-STALL`, `JSC-BLOCKED-WAIT-GC-STARVATION`, `JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`).
- [ ] **Step 4: Measure** each engine's footprint for a display machine against the same profile's slice 5 old-stack machine:
  - the declared reservations (H12);
  - the tab's memory from `performance.measureUserAgentSpecificMemory`, where an engine has it;
  - otherwise the OS process RSS, read from a single snapshot.

  Write the measurement note.
- [ ] **Step 5: Commit** `Tests: Check kgpu display retirement in the memory gate`. Push.

### Task 9: Validation, docs and PR text

- [ ] **Step 1: Build the canonical products** through agent-job: the full shell image and browser products, not the partial image. Validate against them. No edits to the worktree until every job in Steps 1–4 has ended.
- [ ] **Step 2: Native and Node.**
  - `scripts/dev-shell.sh cargo test -p kgpu-stream -p kandelo-gpu-executor -p kandelo-gl -p kandelo-glsl -p runtime-core -p wasm-posix-shared -p wasm-posix-program-abi --target aarch64-apple-darwin`
  - `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-*.test.ts test/dri-*.test.ts test/sdl2.test.ts'`, once without and once with `KANDELO_TEST_KGPU_DISPLAY=1`.
  - The session and app vitest suites.
  - `scripts/dev-shell.sh bash scripts/check-abi-version.sh` and `scripts/dev-shell.sh cargo xtask dump-abi --check`: unchanged ABI 56, and the program digest unchanged.
- [ ] **Step 3: Browser.**
  - Every `apps/browser-demos/test/kgpu-*.spec.ts`, `kandelo-kgpu-demos.spec.ts` and the four demo specs, on Firefox, WebKit and Chromium, one run at a time.
  - The canonical shared desktop config and `kandelo-scummvm-wayland`: their `test.fail()` cases must fail for the recorded reason (Open decision 1), and every other case must pass.
- [ ] **Step 4: Conformance**, through agent-job, Firefox, then WebKit, then Chromium:
  - dEQP-GLES2 `all` on windows, except `performance` beyond its five `#000` chunks, as in slice 5;
  - the F13 set (`performance.blend#000` and `performance.texture#000` on Chromium; `performance.texture#000` then `stress.draw` in one WebKit browser);
  - `functional.flush_finish` on three engines;
  - dEQP-EGL main families on three engines;
  - `functional.robustness.reset_context` last, in a fresh profile, as in slice 5 review I9.

  Any new Fail against slice 5 is triaged, as in slice 5 Task 11.
- [ ] **Step 5: `./run.sh test browser-memory`** through agent-job, in a no-edit window. Slice 6 changes graphics lifecycle: the first shipped display machine, and the GPU worker at machine switch.
- [ ] **Step 6: Manual check.** Run `./run.sh browser`. In Firefox, open each of the four computers, operate it for a minute, and switch between them. Repeat briefly in WebKit and Chromium. Record what was seen, including any device-state banner, in the smoke note.
- [ ] **Step 7: Docs.**
  - **Architecture**, kgpu section:
    - which shipped programs use kgpu, how a machine becomes a display machine (H3–H6), the executor's delivery (H5), and device state (H9);
    - Known gaps: close "A device kept down needs the embedder", "A live GPU worker needs a memory-group program" and the browser-memory "Slice 6 moves the demos" line;
    - add H2's ordinary-output and desktop consequences, H6's Activity boundary, and Open decision 7's unchecked budget;
    - update "Not in the sysroot" (Task 1).
  - **Shared memory groups:** the ScummVM computer runs `scummvm-static`; the four computers are display machines; the desktop gap.
  - **Browser support:** the engines each computer ran on.
  - **Conformance doc:** the GLES2 window baseline and the EGL reruns.
  - **Package READMEs:** `modeset`, `sdl2-demo`, `freeciv`, `scummvm-static`, `kandelo-gl` and `graphics-cts-kgpu`.
  - **Design doc:** slice 6 as built, with H0–H12 and any deviations, and the slice 7 record from the smoke note.
- [ ] **Step 8: Commit** `Docs: Record kgpu demos and the grouped conformance runner`. Push.
- [ ] **Step 9: PR text.** Update PR #1839's description (`## Why`, `## What changed`, `## Validation`) with a slice 6 section: what moved, the desktop gap, what ran and what did not. Do not hard-wrap it, and do not credit AI tools.

## Open decisions

1. **Freeciv and ScummVM inside Sway and Cage between Task 2b and slice 7 (H2).** The shell image has one Freeciv and one `scummvm-static`. Once they link `kandelo-gl`, they lose their context on the desktops, which stay old-stack machines until slice 7.
   - *Default:* accept this on the integration branch. Record it in Known gaps. Mark the affected Playwright cases `test.fail()` with a reason naming slice 7, so a pass shows up.
   - *Alternatives:*
     - move Sway, Cage and Foot onto kgpu now, which pulls slice 7's largest bring-up into this slice;
     - keep old-stack grouped outputs beside the new ones, which the design rules out ("Two models").
2. **How a machine becomes a display machine (H3).**
   - *Default:* an image-declared runtime feature, `kgpu-display`, which the embedder grants. Slice 8 deletes it.
   - *Alternatives:*
     - derive it from `memory-group` plus `kms`, which would make Sway and Cage display machines and break their old-stack GL now;
     - decide it by profile name in the app, which is package-name special-casing;
     - a URL or descriptor toggle, which may not grant capabilities.
3. **The per-engine bar for this slice (H0).**
   - *Default:* the H0 smoke must pass on Firefox. WebKit and Chromium run and are recorded. Any engine's defect in this slice's own code, or one before the first frame, is fixed here. Everything else goes to slice 7, which follows the design's engine order.
   - *Alternative:* require all three engines to pass, which pulls WebKit group defects forward.
4. **dEQP-GLES2 on kgpu: windows instead of pbuffers (H8).**
   - *Default:* hidden GBM windows on a display machine, for three reasons:
     - it exercises G9's y-flip lowering across every rendering family;
     - it matches the legacy runner's surface type;
     - every target program renders to windows.

     The cost is a new baseline, about four hours per three-engine round. Pbuffers stay available behind `KANDELO_CTS_KGPU_SURFACE=pbuffer`.
   - *Alternative:* keep pbuffers and add a window subset.
5. **Do the shipped demos switch by default, and do their images change?**
   - *Default:* yes to both. The four profiles become kgpu display machines with no user-facing choice. The shell image's metadata changes, and the ScummVM computer runs `scummvm-static` (H7). Binary sizes change (Task 2 measurement). `kandelo-gl` itself is a link input and is not installed.
   - *Alternative:* add "(kgpu)" profiles beside the old ones, which is side-by-side support the design rules out.
6. **How programs get kandelo-gl before the sysroot switch (H1).**
   - *Default:* the `kandelo-gl` package with a private-sysroot helper. Only dependents re-key, with no world rebuild. F16 and the switch stay batched in slice 8.
   - *Alternatives:*
     - the sysroot switch now, which re-keys every package mid-batch and is slice 8's switch;
     - each recipe building the archive itself, the `graphics-cts-kgpu` pattern, which repeats the cargo build per package.
7. **A budget check for display machines (H12).**
   - *Default:* measure and record (Task 8), and add no gate. No machine kind has a production reservation check today. Adding one only for kgpu would be uneven.
   - Revisit if WebKit's constrained profile fails in Task 8.
8. **Device-state UI and restart in this slice (H9).**
   - *Default:* include them. This slice ships the first page whose display depends on the GPU worker, and a device kept down otherwise blanks it with no explanation.
   - *Alternative:* defer them to slice 7.
9. **Fast regression replays** (design, Testing and acceptance) are not assigned to a slice.
   - *Default:* slice 7. The expected images are saved "after visual review", which needs each program to be correct first. This slice records no streams.
10. **GL programs outside the design's list.** LÖVE (part of the browser-memory cycle), `ffplay`, the retro emulators, the plugin `scummvm`, `labwc`, `gtk3`, `wayland-demo` and Cage are not in "Programs usable".
    - At slice 8's switch they get `kandelo-gl` with no bring-up. Those that run outside a group lose GL until iteration 1b.
    - *Default:* no change in slice 6. Ask the maintainer to add them to slice 7, or to accept and document the loss at slice 8.
