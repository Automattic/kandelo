# Rust GPU slice 8: the switch, one world rebuild, final validation and the curated landing — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** PR #1839 becomes mergeable. The old GL stack is deleted in one switch. Every GL program links the Rust driver through the SDK sysroot. One world rebuild produces the artifacts, and the final validation runs on those artifacts only. The branch lands as about 25 curated commits, rebased onto `develop`, whose final tree equals the validated tree.

**Architecture:**
- **The switch** deletes the browser host's GL (`host/src/webgl`), the kernel's synchronous `host_gl_*` imports and old-stack GL dispatch, the C GL and EGL libraries, the G1 per-machine choice with `kms-gl-scanout` and the kernel worker's presenters, and `kandelo.kgpu.v1`.
- **The old program surface stays frozen.** The ABI-56 program digest records the old GL ioctl and record formats, and `abi/supported-program-baseline.json` refuses any change to it. The declarations stay; the kernel answers every old-stack GL request with `ENODEV`. A kgpu display machine already gives that answer today (slice 6 ruling G1), and so does a host without a renderer.
- **The sysroot's `-lEGL` and `-lGLESv2` become `kandelo-gl`.** `scripts/build-musl.sh` builds `crates/kandelo-gl` once and installs the archive under both names. The sysroot's input hash covers the driver's cargo closure, and kandelo-cc's freshness stamp covers its own closure (F16). The `kandelo-gl` package and the private-sysroot helper are deleted.
- **Every machine is a kgpu display machine.** The GPU worker starts at the first kick (architecture, "The GPU worker"), and a group's backing is allocated at the first grouped launch (`docs/shared-memory-groups.md`). So a machine that never draws pays only its construction.
- **One world rebuild** (`./run.sh setup --all`, the canonical products and `scripts/build-programs.sh`) runs after every code change, as one agent-job. Validation then runs on those artifacts, in an order that keeps one browser run at a time.
- **The landing** builds curated commits with git plumbing (a temporary index and `git commit-tree`), not a replayed rebase. Each commit is checked to build, and the last commit's tree hash equals the validated head's.

**Tech stack:** Rust (`runtime-core`, `kernel`, `shared`, `program-abi`, `kandelo-gl`, `kgpu-stream`, `gpu-executor`, `kandelo-cc`, `xtask`), TypeScript hosts (`host/src`), `web-libs/kandelo-session`, `apps/browser-demos`, bash build scripts (`scripts/build-musl.sh`, `scripts/build-programs.sh`), package recipes, Vitest, Playwright (Firefox, WebKit, Chromium), dEQP-GLES2 and dEQP-EGL, `benchmarks/run.ts`, and `scripts/agent-job`.

**Spec:** `docs/plans/2026-11-27-rust-gpu-driver-design.md`. These sections apply:
- Goals ("Clean start, hard switch");
- Anti-goals ("Legacy infection", "Two models");
- Constraints ("ABI");
- Delivery slice 8 ("Switch").

These are inputs too:
- `docs/plans/2026-12-02-rust-gpu-slice7-plan.md`: Task 15, "Rulings carried into this slice", Open decisions 1, 3 and 4, and the slice 8 input list.
- The slice 7 ledger, `.superpowers/sdd/2026-12-02-rust-gpu-slice7-plan/progress.md`.
- The brief, `.superpowers/sdd/2026-12-02-rust-gpu-slice7-plan/slice8-plan-brief.md`.

The ABI rules are in `docs/agent-guidance/abi.md`, `docs/abi-versioning.md`, `docs/persistent-program-compatibility.md` and `docs/program-extensions.md`.

## Maintainer rulings built in

- Slice 8 stays in PR #1839.
- Slice 7 Task 14, the measured account against develop, is skipped. The footprint record (`docs/measurements/2026-12-06-kgpu-vs-develop-footprint.md`) replaces it.
- The WebKit Service Worker soak (F3) is a follow-up.
- Memory and platform performance are separate follow-ups. Their prompts were already given.
- **Landing.** A curated rebase-merge after slice 8:
  - regroup the branch into about 20–30 commits that each build;
  - rebase them onto current `develop`, with no merge commits;
  - verify that the final tree equals the merged tree, and preserve human authorship;
  - then force-push.
- **Versions** (2026-12-06):
  - program ABI 56, unchanged;
  - `HOST_ADAPTER_VERSION` 49 on the branch;
  - `kandelo.kgpu.v1` is deleted in slice 8 with a host-adapter bump;
  - `kandelo.kgpu.v2` is used by kandelo-gl only;
  - `loader.v1`'s REASON (5) and TLS_BASE (6) are additive.
- Carried from earlier slices:
  - **Slice 7 Open decision 1.** Every shipped GL program was brought up in slice 7, so this slice deletes and does not port.
  - **Open decision 3.** Grouped side modules, ruling (a): the plugin `scummvm` runs on kgpu and `scummvm-static` is gone.
  - **Open decision 4.** libc/glue fixes only if a target program needed them. None did: `tiled_sdl_client_resizes` passed (ledger, T2). So the libwayland-egl resize deferral and ARGB fronts stay Known gaps.

## Scope decisions for this slice (K0–K11)

- **K0. What "done" means.**
  - Nothing in the tree (outside `docs/plans` and `.superpowers`) names the deleted stack, except:
    - the frozen ABI records (K2);
    - history entries in `docs/abi-versioning.md`;
    - retired runtime-workaround entries.
  - The census commands in Task 7 Step 1 print only those allowed paths.
  - The world-rebuild artifacts pass the trimmed final validation (K9).
  - The PR description is current.
  - The curated branch's head tree equals the validated head's tree.
- **K1. Versions** (from `docs/agent-guidance/abi.md`).
  - **`ABI_VERSION` stays 56, and the program digest is unchanged.**
    - Removing `host_gl_*` removes kernel imports. That is kernel-host surface, and the classifier calls it compatible.
    - `kandelo.kgpu.v1` is a program extension, outside the base digest. A program that imports it is refused at admission, as any unknown required version is (`docs/program-extensions.md`).
    - The old GL wire formats are program surface (`gl_*`, the `Gl*` structs, the GL ioctl contracts), and they stay byte-identical (K2).
    - The behavior an ABI-56 program can observe is already an ABI-56 behavior. Its old GL requests answer `ENODEV`, as they do on every kgpu display machine since slice 6, and as GL fails on a host with no renderer.
    - A program ABI bump would also pull in "Required changes for the next program ABI" (independent pthread TLS, removing `__wasm_dlopen`). It would invalidate every saved program, against the frozen-baseline policy.
  - **`HOST_ADAPTER_VERSION` goes 49 → 50.** The kernel and host change incompatibly with each other:
    - kernel exports removed (the old presenters' and G1's);
    - request 604 (`KGPU_V1`) and its descriptor removed;
    - the kgpu display attach no longer optional.

    A pre-switch kernel or host built on this branch must fail the exact check against a post-switch one. `develop` is at 48. If `develop` publishes 49 or 50 before the landing, renumber to develop's version plus one at Task 1 or Task 15 (the same procedure as rounds 5 and 9).
  - **Request numbers.** 604 is retired and never reused. `KGPU_V2` stays 605 and `GROUPED_SIDE_MODULE_V1` 606.
  - **`kandelo.kgpu.v2`** has not shipped (it is only on this branch), so its batch lands in v2 itself (K6). After this PR, v2 is immutable.
  - **Unchanged:**
    - `KGPU_STREAM_VERSION`;
    - the kgpu protocol;
    - the GPU worker shell interface;
    - the replay format.

    The switch adds no ops or worker messages. If a task finds it must change one, it bumps it once and re-records the replays in the same task (slice 7 J8).
  - **Build revisions.** Every recipe, image metadata or package README that changes bumps its `build.toml` revision.
- **K2. The frozen old-GL records stay; their implementation goes.**
  - These keep emitting the same snapshot sections:
    - `tools/xtask/src/dump_abi.rs`;
    - the declarations it reads in `crates/shared/src/lib.rs` (the `WPK_GL_*` constants, the `Gl*` structs, the GL ioctl contracts and `gl_*` sections).

    Each such declaration gets a doc comment: "frozen ABI-56 record; the kernel answers this request ENODEV since the Rust GPU switch".
  - Everything that executes the old stack is deleted:
    - kernel dispatch;
    - `gl_query_request.rs`;
    - per-process GL contexts;
    - the old GPU tier of `dri/bo.rs`;
    - host marshalling.
  - `cargo xtask check-program-baseline` and `scripts/check-abi-version.sh` prove the digest did not move.
- **K3. Every machine is a kgpu display machine.**
  - The `kgpu-display` and `kms-gl-scanout` features are deleted, and so is every choice between machine kinds:
    - `gpuDisplay`/`kgpuDisplay` stop being opt-ins;
    - `KmsDisplayKind`'s `"kms"`;
    - the H6 Activity refusals (`KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE` and `OLD_STACK_ACTIVITY_ON_DISPLAY_MACHINE`);
    - the SCUMM-drop refusal off display machines;
    - the shell-shared-desktop boundary notice.
  - **Browser.** `BrowserKernel` always constructs a display: `gpuExecutorUrl` plus a display port.
    - A deployment that does not serve the executor boots a machine without a GPU. GL answers `ENODEV`, and a profile with `kms` fails at boot with `KGPU_EXECUTOR_NOT_SERVED`.
    - A machine whose embedder enables no memory group can start no GL program and no KMS program. A `kms` profile fails at boot with `KGPU_MEMORY_GROUP_NOT_ENABLED`.
  - **Node.** `NodeKernelHost` always runs kgpu. `kgpuWebGL2Factory` stays the renderer option, the null backend stays the default, and the optional `port` stays the sink.
  - **Retired features in image metadata.** An image that declares `kgpu-display` or `kms-gl-scanout` is refused when its metadata is validated: "runtime feature `<name>` was retired by the Rust GPU switch; KMS displays always present through kgpu". Boot inputs are untrusted, and the platform refuses a claim it does not honour (`demo-config.ts`).
  - **Launch rules unchanged.** KMS and GL launches are grouped, and framebuffer launches stay ordinary (slice 6 review I2).
  - **Ordinary terminals still cannot start GL programs.** Slice 7 Task 0 correction 11 (exec admits a GL program into a group) never ran. Maintainer decision M3.
- **K4. Link-only GL programs.** The sysroot switch relinks every package that names `-lEGL`/`-lGLESv2`, with no recipe change beyond the stub paths in its `build.toml` inputs and a revision bump.

  | Program | Today | Slice 8 | Run-time result |
  |---|---|---|---|
  | `labwc` | not shipped, retired from the gallery, specs `test.skip` | **delete** the package, its specs and its gallery traces (M4) | — |
  | `wayland-demo` | not in the shell image | relink | ordinary launch; any GL call fails `eglInitialize` (`EOPNOTSUPP`, 1b) |
  | `waybar` | not in the shell image | relink | same as `wayland-demo` |
  | gtk3 demos (`gtk3` package outputs and the `programs/` gtk smokes) | not in the shell image | relink | same; GTK makes no GL call without GtkGLArea (slice 7 ledger, sfwbar) |
  | `sfwbar` | shipped, link-only through GTK | relink | must keep passing `--no-gpu` or import only v2 with no GL call (`sfwbar_makes_no_gl_call`) |
  | retro emulators, dosbox-pure, tyrquake, fbdoom | shipped; `/dev/fb0` | nothing; their recipes have no EGL, GLES or SDL dependency | unchanged; Task 9's import check pins no kgpu import |
  | plugin `scummvm` | kandelo-gl through the package (slice 7 Task 9) | drop the `kandelo-gl` dependency and link through the sysroot | grouped on display machines, which is now every machine; its ordinary output fails `eglInitialize` outside a group (1b) |
  | `sdl-dsp-test`, `sdl2-mixer-playwave` (test packages linking SDL2) | old stack | relink | audio tests; no GL call |

  Document under architecture Known gaps, in one entry (iteration 1b): "GL outside a group: a program that links the driver and runs ordinary fails `eglInitialize` with one `EOPNOTSUPP` line".
- **K5. Old-stack fixtures and suites.**
  - **Deleted:**
    - every test whose subject is the old stack: `host/test/webgl-*.test.ts` (86 files);
    - the old-stack `dri-*` cases;
    - `host/vitest.graphics.config.ts`;
    - `apps/browser-demos/test/webgl-*.spec.ts` and the support workers that import `host/src/webgl`;
    - `tests/graphics/libc/` with `run-libc-unit.sh` and `run-egl-import-custody.sh`;
    - `tests/graphics/essl3-translation-check/` and `tests/graphics/shader-rewrite-check/`;
    - the C fixtures that include the stubs' interfaces (`host/test/fixtures/gles-*.c`, `egl-native-display.c`, `old-stack-gl-context.c`; see Step 3).
  - **Rule for the rest.** A fixture or test whose subject is a program's behavior (DRI, KMS, GBM, SDL2, Wayland) moves to kgpu: it links through the sysroot and runs grouped, with `KANDELO_TEST_KGPU_DISPLAY=1` becoming the only mode. A fixture whose subject is the old stack's internals is deleted.
  - **The legacy dEQP runner.**
    - `graphics-cts` and `graphics-cts-egl` (the old-stack builds) and the runner's `--stack legacy` are deleted.
    - `graphics-cts-kgpu` is renamed `graphics-cts`, as its README's removal condition says, and `--stack` goes.
    - The Playwright graphics configs and `.github/actions/detect-change-scope/ci-scope-paths.sh` follow the rename.
  - **wlroots `package.toml`.** The comment's "host's WebGL2 bridge" becomes "the kgpu driver (`kandelo-gl`) through the sysroot's libEGL/libGLESv2". The recipe is re-keyed anyway by the sysroot switch.
  - **Runtime workarounds.** The entries whose only code sites were in `host/src/webgl` become `status = "retired"`, with `retired_reason = "code removed by the Rust GPU switch"`, and keep their history:
    - CHROMIUM-COPY-TEX-RESPEC;
    - CHROMIUM-TEXTDECODER-REJECTS-SHARED-VIEWS;
    - CHROMIUM-WEBGL-FINISH-RETURNS-EARLY;
    - FIREFOX-OFFSCREEN-CONTEXT-REACQUISITION;
    - FIREFOX-RENDERBUFFER-EMPTY-SIZE;
    - FIREFOX-SAMPLER-ARRAY-DISPATCH-LINK-CRASH;
    - FIREFOX-VALIDATE-UNLINKED-PROGRAM;
    - FIREFOX-VERTEX-DEPTH-RANGE-UNIFORM;
    - WEBKIT-WEBGL-FINISH-RETURNS-EARLY;
    - V8-GL-HEAP-QUERY-REPLY.

    An entry that still has a kgpu code site keeps it and drops only the deleted sites. The registry checker decides (`tests/runtime-workarounds/README.md`, "Statuses").
- **K6. The v2 batch** (slice 6 and slice 7 rulings; the ledger's slice-8 version batch).
  - `kgpu_v2::ERRORS` gains `EINTR` (a context create waiting out a device restart, T1; Task 3 review M4), `EIO`, `ENOENT`, `EPERM` and `EMFILE`. The driver maps each to its EGL or GL answer, with a native test per errno.
  - **The non-blocking-submit flag.** It is defined in v2's `flags`. A submit with it set answers `EAGAIN` where it would park, and the driver issues it under the lock and retries without the lock (architecture, "Userspace driver"). It lands now: after v2 ships, a new flag meaning would need a v3. Maintainer decision M5 may drop it.
  - **Linking and headers.**
    - v2 is added to `libc/glue/kandelo-link-imports.txt` (`linkAllowance: true`), and v1 is removed from it.
    - `crates/kgpu-stream/include/kandelo/kgpu_v2.h` moves to `libc/musl-overlay/include/kandelo/kgpu_v2.h`. It is generated by `cargo xtask program-extensions`, which checks it for drift.
    - `libc/musl-overlay/include/kandelo/kgpu.h` (v1) is deleted.
  - Everything K6 changes under `libc/` is a global input. It lands before the world rebuild and is built only by it.
- **K7. F16 and the sysroot switch.**
  - **The sysroot.** `scripts/build-musl.sh` runs `crates/kandelo-gl/build-archive.sh` in place of `scripts/build-gles-stubs.sh`. It installs the archive as `sysroot/lib/libEGL.a` and `sysroot/lib/libGLESv2.a`, with `egl.pc` and `glesv2.pc`. `scripts/build-gles-stubs.sh` is deleted.
    - Its callers are updated: `crates/fork-instrument/src/contract_inventory.rs`, `tools/xtask/src/local_build.rs`, `scripts/build-musl.sh`, `images/vfs/scripts/stage-sdk-sysroot.sh` and the `build.toml` inputs of `kandelo-sdk`, `kandelo-sdk-browser-bundle`, `cage`, `labwc`, `modeset`, `sdl-dsp-test`, `sdl2-demo`, `sdl2-mixer-playwave`, `sdl2`, `sway`, `wayland-demo` and `wlroots`.
    - Its mentions in docs are updated too: `docs/package-management.md`, `docs/graphics/compatibility-v1.md` and `docs/future-improvements.md`.
  - **wasm64.** `sysroot64` gets no GL archives. A wasm64 `-lEGL` fails to link, which is the wasm32-only boundary (architecture Known gaps, "wasm32 only").
  - **Freshness, derived from inputs.** Reuse the existing facility, `tools/xtask/src/cargo_closure.rs`: its `cargo:<crate>` build-input tag and `cargo xtask workspace-closure-sha`, which `crates/kandelo-gl/build-archive.sh` already uses for its own key.
    - The sysroot's inputs declare `cargo:kandelo-gl`.
    - kandelo-cc's freshness stamp is computed from `workspace-closure-sha --crates kandelo-cc` (F16), not from a hand list.

    So a change to any crate in either closure re-keys the sysroot or the SDK.
  - **The `kandelo-gl` package** (`packages/registry/kandelo-gl`) and `scripts/kandelo-gl-sysroot.sh` are deleted, with every `kandelo_package_use_kandelo_gl` call and `kandelo-gl@0.1.0` dependency (cage, ffmpeg, freeciv, graphics-cts-kgpu, love, modeset, scummvm, sdl2-demo, sway).
    - The packages keep `scripts/check-kgpu-gl-imports.py`.
    - `scripts/build-programs.sh` drops `local-binaries/libkandelo_gl.a`. `kgpu-*` programs link `-lEGL -lGLESv2` from the sysroot, and the old-stack auto-append at lines 256–267 goes.
- **K8. The C stubs and libwayland-egl.**
  - Delete with `git rm`, without opening them:
    - `libc/glue/libglesv2_stub.c`;
    - `libc/glue/libegl_stub.c`;
    - `libc/glue/gl_abi.h`.
  - `libc/glue/libwayland-egl.c` includes `gl_abi.h`. Remove the include, compile, and supply each missing name from the file's own hooks (`wayland-native.h`, `gbm_window.h`) and the Khronos headers. Never consult the deleted header, its history or the old stubs. If a name cannot be supplied that way, stop and report it.
  - `libc/glue/drm_owned.c`:
    - Determine its users with `git grep -l` and by reading the named live files (`libc/glue/libgbm_stub.c`, `libc/glue/libwayland-egl.c`, `scripts/build-musl.sh`, `scripts/build-dri-stubs.sh`).
    - If only the deleted stubs and `tests/graphics/run-libc-unit.sh` use it, delete it.
    - Its ABI records stay (K2).
  - `libc/glue/drm_format_info.h`'s comment about `host/src/webgl` is reworded.
- **K9. Final validation on the world-rebuild artifacts only.** This is slice 7 Task 15 Steps 1–6, trimmed:
  - Task 14 is skipped (ruling);
  - the WebKit SW soak is a follow-up (F3);
  - performance against develop is the general benchmark suites, not the Sway account.

  It adds:
  - the general benchmark suites on Node and browser against develop at the freeze commit;
  - a production-bundle footprint sample;
  - the canonical-image WebKit cases (memory switch, the canonical startup cases, activity-launcher's WordPress);
  - the three open items, which Task 1 settles before the rebuild.

  If a run fails, the defect is fixed in a side worktree and lands in the curated history. Reruns use a targeted rebuild only if the maintainer accepts it (M6). Otherwise the defect is recorded as an open failure in the PR.
- **K10. One world rebuild, one browser run at a time.**
  - No worktree edits while a job runs. Code written meanwhile goes in a side worktree under `.scratch/` and is cherry-picked afterwards.
  - `develop` is frozen at the commit Task 1 merges (`D`). Task 8 re-merges only if `develop` moves before the rebuild starts. After that, the PR lands on `D`, and a later `develop` move is the maintainer's call at merge time (M7).
- **K11. The landing builds the curated history with plumbing** (Task 15). Commits are tree snapshots: `D`, plus the final contents of the paths in groups 1..k.
  - Commit k is made with a temporary index (`GIT_INDEX_FILE`), `git read-tree`, `git update-index --index-info` and `git commit-tree`. Nothing is checked out in the worktree, and there is no `rebase -i`, stash, `reset --hard` or `checkout -- <path>`.
  - A file that two groups need goes to the later group. Each commit is checked in a side worktree.
  - Tree equality is exact: `git rev-parse <curated>^{tree}` equals `git rev-parse <validated>^{tree}`.

## Global constraints

- **Clean room** (design anti-goal "Legacy infection").
  - Never open:
    - `host/src/webgl/**`;
    - `libc/glue/libglesv2_stub.c`;
    - `libc/glue/libegl_stub.c`;
    - `libc/glue/gl_abi.h`.
  - Never follow an include of `gl_abi.h`, and never read those files' history (`git show`, `git log -p`).
  - Deleting them with `git rm` is allowed, and so is finding references with `git grep -l` (file names only).
  - Name `libc/glue` files explicitly. Never grep across `libc/glue/*.c` contents.
  - The kernel's old-stack Rust and the host's old-stack TypeScript outside `host/src/webgl` may be read only as far as needed to delete them.
- **No compatibility layer, flag or fallback** (anti-goal "Two models"). Nothing keeps an old-stack path alive "for now".
- **Truthful failure.** An old-stack request answers `ENODEV` with one kmsg line per process: "old-stack GL request refused: the Rust GPU switch removed it; relink against the SDK's libEGL/libGLESv2". A retired image feature is refused by name. A GL program outside a group prints the driver's one `EOPNOTSUPP` line.
- **Rust decides; hosts move bytes** (`docs/agent-guidance/host-runtime.md`). Deleting the opt-in moves no policy into TypeScript.
- **Versions and derived data.** Regenerate the following through their generators, never by hand, and check each for drift in normal validation:
  - `abi/snapshot.json`;
  - `abi/program-extensions.json`;
  - `host/src/generated/*`;
  - `scripts/resolve-binary.bundle.mjs` (`bash scripts/build-resolve-binary-bundle.sh`, then `bash scripts/test-resolve-binary-bundle.sh`);
  - the generated header.
- **Repository rules.**
  - Every build and test goes through `scripts/dev-shell.sh`.
  - One vitest or Playwright run at a time per worktree. Runs over 10 minutes go through `scripts/agent-job start`, and a subagent does not wait on whole-tree builds.
  - Never `git stash`, `git reset --hard` or `git checkout -- <path>`. Stage explicit paths only, and never `tests/sortix/os-test`, `tests/libc/libc-test` or `.serena/`.
  - Commit titles are `Area: Purpose`, with bodies wrapped at 72 columns and no AI credit. Push after every committing step.
  - Host target triple: `aarch64-apple-darwin`.
  - Run `df -h /Users/brandon` before every build, and stop below 5 GiB free.
  - Browser tests stay quiet through the shared Playwright fixture.

## Review focus

1. **A frozen ABI-56 program that uses the old stack.** A saved program, or a stale cached artifact linked with the old stubs, issues old GL requests. A person expects a clean failure, not a hang, a kernel trap or a fake success.
   - Pinned in Task 2: `old_gl_requests_answer_enodev` (native, every old-stack request number).
   - Pinned in Task 3: `frozen_old_stack_program_fails_cleanly` (Node). It runs a pre-switch binary, frozen in Task 2 with its manifest, and expects it to exit with no kernel fault and with the kmsg line.
2. **A `?vfs=` image that declares `kgpu-display` or `kms-gl-scanout`** is refused by name, not ignored. Pinned in Task 4: `retired_runtime_features_are_refused` (`web-libs/kandelo-session/test/demo-config.test.ts`).
3. **A deployment without the GPU executor, or without memory groups.**
   - A shell computer boots, and GL answers `ENODEV`.
   - A `kms` profile fails at boot with the named message.

   Pinned in Task 4: `machine_without_executor_boots_without_gpu` and `kms_profile_without_executor_is_refused` (`kgpu-display.test.ts`).
4. **Link-only programs gain no run-time requirement.** sfwbar, the GTK smokes and waybar must launch ordinary and draw with no GL call after the relink. Pinned in Task 9:
   - the shell image's import check over every installed program (the shipped-GL check);
   - `gtk3-smoke` and `sfwbar_makes_no_gl_call` on Node.
5. **No artifact built before the switch survives the rebuild.** Every package's cache key must change, because the sysroot inputs changed. A stale old-stack archive served from the cache would bring the old stack back. Pinned in Task 8 Step 5: `every_package_rekeyed_by_switch`. It compares each shell member's key in the pre-switch root record with the post-switch one, and fails on any equal key whose package links the sysroot.

---

## Census: every reference to the deleted stack and the task that owns it

Collected with `git grep -l` only (file names), excluding `docs/plans`, `.superpowers` and the deleted files themselves, at `920e778a12`. Task 7 Step 1 repeats the commands; every listed file must then be deleted or appear only in K0's allowed set.

**`host/src/webgl` (111 files, about 24,000 lines; deleted in Task 3).** Importers:
- Task 3, host: `host/src/{browser-kernel-host,browser-kernel-worker-entry,kernel-worker,kernel,node-kernel-worker-entry,types}.ts`, `host/src/dri/scanout-format.ts`, `host/src/kgpu/gpu-worker.ts` (comment or shared helper; keep only what kgpu uses).
- Task 3, tests: `host/test/webgl-*.test.ts` (86, deleted); `host/test/{dri-cube-pyramid,dri-kms-gl-attach-ordering,dri-multiplex,kernel-public-scratch,kernel-scratch-contract,process-view-teardown}.test.ts`; `host/test/support/image-write-audit.ts`; `host/vitest.graphics.config.ts`.
- Task 3, browser tests: `apps/browser-demos/test/webgl-*.spec.ts` (9); `apps/browser-demos/test/support/{egl-record-worker,fence-query-worker,foreign-retirement-worker,gl-program-publication-fault,gl-program-publication-reset,gl-reset-retirement,image-storage-worker,share-context-worker,surface-routing-worker,surfaceless-worker}.ts`; `apps/browser-demos/test/graphics-cts-suite.run.ts`; `apps/browser-demos/vite.config.ts`.
- Task 2: `crates/runtime-core/src/syscalls.rs` and `crates/shared/src/lib.rs` (comments next to frozen records).
- Task 7: `libc/glue/drm_format_info.h`; `tests/graphics/{essl3-translation-check,shader-rewrite-check}/*`; `tests/graphics/libc/image-ownership.c`; the ten runtime-workaround entries in K5.
- Task 14 (docs): `docs/{abi-versioning,architecture,browser-support}.md`, `docs/graphics/{compatibility-v1,conformance-testing}.md`.

**`host_gl_*` (46 files).**
- Task 2: `crates/kernel/src/wasm_api.rs`, `crates/program-abi/src/lib.rs`, `crates/runtime-core/src/dri/implicit_sync.rs`, `crates/shared/src/lib.rs`, `tools/xtask/src/dump_abi.rs`, `abi/snapshot.json`.
- Task 3: `host/src/{kernel-worker,kernel}.ts`; `host/test/{dri-cleanup-status,dri-cube-pyramid,dri-kms-gl-attach-ordering,kernel-public-scratch,kernel-scratch-contract}.test.ts` and the `host/test/webgl-*` files it lists; the eleven `apps/browser-demos/test/support/*` workers above plus `gl-batch-oom-diagnostic.ts`, `gl-error-drain-receipt.ts` and `gl-program-lifetime.ts`.
- Task 7: `programs/sdl2/{renderer.h,sound_shader.h}`, `scripts/check-kgpu-gl-imports.py` (keeps refusing `host_gl_*` as a negative check), `packages/registry/kandelo-gl/README.md` (deleted).
- Task 14: `docs/{abi-versioning,architecture,browser-support}.md`, `docs/graphics/compatibility-v1.md`.

**The C stubs and `gl_abi.h` (45 files).**
- Task 6: `scripts/build-gles-stubs.sh` (deleted); `libc/glue/libwayland-egl.c`; `images/vfs/scripts/build-kandelo-sdk-zip.sh`; the stub paths in the `build.toml` inputs of `labwc`, `libwayland`, `sdl-dsp-test`, `sdl2-mixer-playwave`, `sdl2`, `wayland-demo` and `wlroots`; `crates/shared/src/lib.rs` (comments).
- Task 7: `host/test/fixtures/gles-*.c` (10) and `host/test/webgl-op-contract.test.ts`; `programs/{egl_dmabuf_smoke,egl_fork_reinitialize}.c`, `programs/sdl2/renderer.c`, `programs/wlcompositor/wlcompositor.c`; `tests/graphics/libc/*` (14) and `tests/graphics/run-{libc-unit,egl-import-custody}.sh`; `tests/runtime-workarounds/V8-GL-HEAP-QUERY-REPLY/entry.md`.
- Task 14: `docs/{abi-versioning,package-management}.md`.

**`build-gles-stubs` callers (Task 6):** `crates/fork-instrument/src/contract_inventory.rs`, `tools/xtask/src/local_build.rs`, `scripts/build-musl.sh`, `images/vfs/scripts/stage-sdk-sysroot.sh`, `packages/registry/sdl2/build-sdl2.sh`, `packages/registry/waybar/build-waybar.sh`, and the `build.toml` files of `cage`, `kandelo-sdk`, `kandelo-sdk-browser-bundle`, `labwc`, `modeset`, `sdl-dsp-test`, `sdl2-demo`, `sdl2-mixer-playwave`, `sdl2`, `sway`, `wayland-demo` and `wlroots`. Docs (Task 14): `docs/{future-improvements,package-management}.md`, `docs/graphics/compatibility-v1.md`.

**G1: `kgpu-display`/`kgpuDisplay`/`gpuDisplay` (61 files) and `kms-gl-scanout` (9 files); all Task 4 unless named.**
- Session: `web-libs/kandelo-session/src/{demo-config,image-activities,index,kernel-host,kgpu-display}.ts`; `web-libs/kandelo-session/test/{demo-config,demo-dock-action,kandelo-session,kgpu-display}.test.ts`.
- Hosts: `host/src/{browser-kernel-host,browser-kernel-protocol,browser-kernel-worker-entry,kernel-worker,kgpu-node,node-kernel-host,node-kernel-protocol,node-kernel-worker-entry}.ts`, `host/src/kgpu/{display-sink,kgpu-host,protocol}.ts`.
- App: `apps/browser-demos/pages/kandelo/app/App.tsx`, `apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts`, `apps/browser-demos/pages/kandelo/panes/Modeset.tsx` (`kmsAttachCanvas`).
- Images and packages:
  - `packages/registry/shell/source-rootfs-shell-demo{,-profiles}.json`, `packages/registry/freeciv-browser-bundle/sessions.json`, `apps/usage-stats/catalog.json`;
  - `images/vfs/scripts/build-source-rootfs-shell-image.ts` (the kgpu pin check becomes "every `kms` profile is grouped");
  - `packages/registry/game-import/game-import.py` and `tests/package-system/game-import_test.py`;
  - `tests/package-system/source-rootfs-shell-bridge.test.ts`.
- Tests:
  - Node: `host/test/{centralized-test-helper.ts,dri-egl-native-window,dri-kms-gl-attach-ordering,dri-kms-pageflip,graphics-cts-kgpu-guest,input-attach-source,kernel-scratch-contract,kgpu-demos,kgpu-desktop,kgpu-display,kgpu-host,sdl2}.test.ts`, `host/test/fixtures/{kgpu-atomic-dumb,kgpu-park-signal}.c`;
  - browser: `apps/browser-demos/test/{activity-launcher,game-content-drop,kgpu-egl-gbm,kgpu-egl-image,kgpu-egl-wayland,kgpu-gl-image,kgpu-kms,dri-cursor-import,dri-egl-resize,dri-kms-inheritance,dri-scanout-formats,gbm-native-kms,kandelo-kms-viewport,wlroots-rebuilt-consumers,wlroots-rendered-session}.spec.ts`, `apps/browser-demos/test/{shell-shared-desktop.check.ts,support/wayland-desktop.ts}`;
  - CTS: `tests/graphics/cts-guest.ts` and `programs/kgpu-{egl-gbm,egl-wayland,kms-dumb}.c` (Task 7).
- Docs (Task 14): `docs-site/guide/vfs-images.md`, `docs/{architecture,browser-support,shared-memory-groups}.md`, `docs/graphics/kgpu-conformance.md`. The three `docs/measurements/*` notes stay as records.

**The kernel worker's presenters (Task 3).**
- `host/src/dri/{kms-bitmap-display,kms-bitmap-display-bootstrap,kms-bitmap-display-worker,kms-bitmap-recovery,kms-bitmap-relay,cursor-plane,kms-gamma}.ts` and the presenter parts of `host/src/kernel-worker.ts`.
- `host/src/dri/scanout-format.ts` and `kms-registry.ts` stay if `host/src/kgpu/webgl2-backend.ts` or `kernel.ts` still import them after the deletion. Decide by `git grep -l`.

**`kandelo.kgpu.v1` (38 files).**
- Task 5: `crates/program-abi/src/program_extensions.rs`, `crates/shared/src/{host_abi,kgpu,lib}.rs`, `crates/runtime-core/src/{dri/kgpu/mod.rs,dri/kgpu/wait.rs,process_table.rs,wait_park.rs,wait_queue.rs,wakeup.rs}`, `crates/kernel/src/{lib,wasm_api}.rs`, `crates/wasm-artifact/src/{grouped_memory,program_extensions}.rs`, `crates/kandelo-gl/{Cargo.toml,src/kgpu.rs}`, `tools/xtask/src/{dump_abi,program_extensions}.rs`, `abi/program-extensions.json`, `host/src/generated/{abi,program-extensions}.ts`, `host/src/worker-main.ts`, `scripts/resolve-binary.bundle.mjs`, `scripts/check-kgpu-gl-imports.py`, `libc/glue/kandelo-link-imports.txt`, `libc/musl-overlay/include/kandelo/kgpu.h` (deleted).
- Task 5 tests: `host/test/{kgpu-boundary,kgpu-gl-link,kgpu-host}.test.ts`, `host/test/fixtures/{kgpu-boundary,kgpu-host}.c`, `programs/{kgpu-clear,kgpu-gl-link}.c`, `apps/browser-demos/test/kgpu-clear.spec.ts` (each moves to v2 or is deleted if its subject is v1).
- Task 14: `docs/{abi-versioning,architecture,program-extensions}.md`, `packages/registry/graphics-cts-kgpu/README.md`.

**In-tree "until slice 8" markers (each closed by its task):**
- Task 4: `web-libs/kandelo-session/src/{demo-config,kgpu-display}.ts`, `apps/browser-demos/test/shell-shared-desktop.check.ts:63`, `host/src/{browser-kernel-host,node-kernel-host}.ts`.
- Task 5: `crates/kandelo-gl/src/kgpu.rs:3,103`, `crates/program-abi/src/program_extensions.rs:121`, `crates/shared/src/lib.rs:109`, `crates/runtime-core/src/dri/kgpu/mod.rs:127`.
- Task 6: `scripts/build-programs.sh:700`, `scripts/kandelo-gl-sysroot.sh` (deleted), `packages/registry/kandelo-gl/*` (deleted), `packages/registry/graphics-cts-kgpu/README.md` (Task 7).
- Task 14: `docs/architecture.md:9512,9516,9563,10638,10678,10703`, `docs/program-extensions.md:311,338,409`.

---

### Task 1: Settle the open items on today's artifacts, then merge develop (freeze `D`)

The three open items predate the switch and touch no old-stack code. They are root-caused now, on the current partial artifacts (built for `920e778a12`), so any fix lands in the one world rebuild. One browser run at a time, and no worktree edits while a run is live.

**Files:** decided by root causes. Evidence goes in `.context/s8t1/`; findings go in the ledger, `.superpowers/sdd/2026-12-06-rust-gpu-slice8-plan/progress.md` (create it).

- [ ] **Step 1: Firefox SFWBar, `kandelo-sfwbar.spec.ts:713`** (a task tooltip never appears; it predates the input change).
  - Reproduce on Firefox alone, three runs: `scripts/dev-shell.sh bash -c 'cd apps/browser-demos && npx playwright test --project=firefox test/kandelo-sfwbar.spec.ts:713 --repeat-each=3'`.
  - Then bound one source step into sfwbar's tooltip path (GTK hover timeout → `gtk_tooltip` → layer-shell popup) against the guest input path (page pointermove → kernel input → Sway's seat), as `superpowers:systematic-debugging` prescribes.
  - Pass: the case passes three of three after a fix at the owning layer, with a test at that layer; or a finding naming the layer and the reason, which goes to the maintainer as a known gap (M6).
- [ ] **Step 2: The game-archive read cost** (5–10 ms per 64 KiB through repeated seeks; kernel and VFS).
  - Measure on Node with the SNKRX archive: `strace`-style kmsg or `KANDELO_SYSCALL_TRACE` counts of `lseek` and `read` per 64 KiB, and the time per call through the grouped syscall path, against an ordinary launch.
  - Root-cause in `runtime-core` (VFS lazy-member reads or seek handling), and fix it there with a native test, `lazy_member_sequential_reads_do_not_reinflate`, if the seek re-inflates or re-reads the member from its start.
  - Pass: the per-64-KiB cost before and after, with the test failing before the fix. Or a measured finding that the cost is the grouped round trip (35–40 µs per syscall, ledger) times the call count, which goes to the platform-performance follow-up.
- [ ] **Step 3: The WebKit dock delay** (1.4 s from click to exec when replacing a game; round 13c).
  - Reproduce with the dock replacement on WebKit, five runs. Time the phases: click, session action, kernel exec, first present. Use the session's existing timing marks, or add marks.
  - Pass: a root cause at its layer with a fix and a test that fails before it, or a phase breakdown that names the slow phase for the maintainer (M6).
- [ ] **Step 4: Commit each fix separately** (`<Area>: <outcome>`). Push.
- [ ] **Step 5: Merge `origin/develop`.**
  - `git fetch origin develop`, then `git merge origin/develop`. Record `D = git rev-parse origin/develop` in the ledger.
  - Resolve conflicts in favor of both sides' intent. If develop's `HOST_ADAPTER_VERSION` is 49 or more, renumber the branch to develop's plus one, and record it in `docs/abi-versioning.md` ("Integrated kgpu contracts…").
  - Regenerate:
    - `scripts/dev-shell.sh bash scripts/check-abi-version.sh update`;
    - `scripts/dev-shell.sh cargo xtask program-extensions`;
    - `bash scripts/build-resolve-binary-bundle.sh`.
  - Run:
    - `scripts/dev-shell.sh cargo test -p runtime-core -p wasm-posix-shared -p wasm-posix-program-abi --target aarch64-apple-darwin`;
    - `scripts/dev-shell.sh bash scripts/check-abi-version.sh`.
  - Commit the merge with the regenerated files. Push.

### Task 2: Kernel: answer old-stack GL with ENODEV, drop `host_gl_*`, adapter 50

**Files:**
- Modify:
  - `crates/runtime-core/src/syscalls.rs`, `crates/runtime-core/src/process.rs`, `crates/runtime-core/src/dri/{bo,implicit_sync,mod}.rs`, `crates/runtime-core/src/lib.rs`;
  - `crates/kernel/src/wasm_api.rs`;
  - `crates/shared/src/lib.rs` (`HOST_ADAPTER_VERSION = 50`; frozen-record comments, K2);
  - `crates/program-abi/src/lib.rs`, `tools/xtask/src/dump_abi.rs` (only to keep emitting frozen sections from the kept declarations);
  - `abi/snapshot.json`, `host/src/generated/abi.ts`, `scripts/resolve-binary.bundle.mjs`;
  - `docs/abi-versioning.md` (new top entry "Host adapter 50: the Rust GPU switch");
  - `crates/runtime-core/src/syscalls_owned_tests.rs`.
- Delete: `crates/runtime-core/src/gl_query_request.rs`.
- Create:
  - `crates/runtime-core/src/dri/old_gl_tests.rs`;
  - `host/test/fixtures/frozen/old-stack-gl-context.wasm` with `host/test/fixtures/frozen/README.md`, which names the source (`host/test/fixtures/old-stack-gl-context.c`), the commit it was built at, the build command and the sha256.

**Interfaces:**
- Produces:
  - `pub(crate) fn refuse_old_gl(pid: Pid, request: u32) -> i64`, which returns `-ENODEV` and writes the kmsg line from Global constraints ("Truthful failure") once per process;
  - `HOST_ADAPTER_VERSION: u32 = 50`.

- [ ] **Step 1: Freeze the pre-switch binary.** Before any deletion, build `host/test/fixtures/old-stack-gl-context.c` the way `host/test/dri-kms-gl-attach-ordering.test.ts` builds it today (`compileSdkFixture`), against the current sysroot. Copy it to `host/test/fixtures/frozen/`, and write its README with the commit, command and sha256. A frozen fixture is verified against its pinned source and artifact (CLAUDE.md, step 6). Commit `Tests: Freeze a pre-switch old-stack GL program`.
- [ ] **Step 2: Write the failing tests** in `dri/old_gl_tests.rs`:
  - `old_gl_requests_answer_enodev`: every old-stack request number recorded in `shared` (`ioctl_request_contracts` GL entries and the `WPK_GL_*` requests) answers `-19`, on a display machine and off one. The kmsg line appears once per process.
  - `old_gl_answer_changes_no_state`: the process's DRI, BO and fd tables are unchanged after each refused request.
- [ ] **Step 3: Run** `scripts/dev-shell.sh cargo test -p runtime-core --target aarch64-apple-darwin old_gl_`. Expected: FAIL (the requests are served off display machines).
- [ ] **Step 4: Implement.** Route every old-stack request to `refuse_old_gl`. Delete:
  - the old-stack dispatch, per-process GL contexts, `gl_query_request.rs` and the old GPU tier in `dri/bo.rs`;
  - GPU-tier BOs: a GPU-tier allocation is a kgpu BO, or fails `ENODEV` with no executor;
  - every `host_gl_*` import in `crates/kernel/src/wasm_api.rs`.

  Keep every declaration `dump_abi` reads (K2). Set `HOST_ADAPTER_VERSION` to 50.
- [ ] **Step 5: Regenerate and check.**
  - `scripts/dev-shell.sh bash scripts/check-abi-version.sh update`.
  - The snapshot diff may touch only `abi_surfaces.kernel_host` sections (`kernel_imports` removals, `kernel_exports`, `host_adapter`, `dri_cleanup_status`). If any program-surface section changes, the task is wrong: restore the declaration.
  - `scripts/dev-shell.sh cargo xtask check-program-baseline` passes.
  - `scripts/dev-shell.sh bash scripts/check-abi-version.sh` passes, with the digest line unchanged.
  - `bash scripts/build-resolve-binary-bundle.sh && bash scripts/test-resolve-binary-bundle.sh`.
- [ ] **Step 6: Run** `scripts/dev-shell.sh cargo test -p runtime-core -p wasm-posix-shared -p wasm-posix-program-abi -p kandelo --target aarch64-apple-darwin` (`kandelo` is `crates/kernel`). Expected: PASS, including `old_gl_`.
- [ ] **Step 7: Write the abi-versioning entry.** It says:
  - why program ABI 56 and its digest stay (K1);
  - which records are frozen;
  - the `ENODEV` answer;
  - the removed imports and exports;
  - that request 604 is retired by Task 5 in the same adapter version.
- [ ] **Step 8: Commit** `Kernel: Refuse old-stack GL requests and drop the host GL imports`. Push.

### Task 3: Host: delete the WebGL bridge and the kernel worker's presenters

**Files:**
- Delete:
  - `host/src/webgl/` (`git rm -r`);
  - the presenter files in the census;
  - `host/test/webgl-*.test.ts`, `host/vitest.graphics.config.ts`;
  - `apps/browser-demos/test/webgl-*.spec.ts` and the support workers in the census.
- Modify:
  - the census host files;
  - `host/test/{dri-*,kernel-public-scratch,kernel-scratch-contract,process-view-teardown}.test.ts` (drop old-stack cases; keep kgpu ones);
  - `host/test/support/image-write-audit.ts`;
  - `apps/browser-demos/vite.config.ts`;
  - `host/package.json` scripts that name the graphics config.
- Create: `host/test/old-gl-refusal.test.ts`.

**Interfaces:**
- Consumes: Task 2's kernel (no `host_gl_*` imports) and the frozen binary.
- Produces: hosts with no old-stack code path. KMS presents only through `KgpuHost` and the display sink.

- [ ] **Step 1: Write the failing test** `frozen_old_stack_program_fails_cleanly` (`host/test/old-gl-refusal.test.ts`, Node). It launches `host/test/fixtures/frozen/old-stack-gl-context.wasm` ordinary and grouped, and asserts:
  - the process exits within 30 s;
  - the kernel worker records no fault;
  - kmsg holds the refusal line;
  - `dmesg` holds no trap.
- [ ] **Step 2: Rebuild the kernel** (`scripts/dev-shell.sh ./run.sh build kernel`, about four minutes; announce it), then run the test. Expected: PASS, because Task 2's kernel already refuses the requests; checked out at Task 2's parent, it fails. The test guards Step 3's deletions.
- [ ] **Step 3: Delete and adapt.** Remove `host/src/webgl` and the presenters.
  - Every KMS path in `kernel-worker.ts` goes through kgpu display records.
  - Delete `kmsAttachCanvas` from both hosts and the session (`kernel-host.ts`), along with its callers in `Modeset.tsx` and the specs in the census.
  - Delete the old-stack cases from the census tests. A `dri-*` case whose subject is DRI, KMS or GBM behavior keeps running, with `KANDELO_TEST_KGPU_DISPLAY=1` made the only mode: remove the variable and make the display machine the default in `centralized-test-helper.ts`.
- [ ] **Step 4: Type-check and run.**
  - `scripts/dev-shell.sh bash -c 'cd host && npx tsc --noEmit -p . && npx vitest run test/old-gl-refusal.test.ts test/kgpu-*.test.ts test/dri-*.test.ts test/kernel-scratch-contract.test.ts test/kernel-public-scratch.test.ts'`.
  - `scripts/dev-shell.sh bash -c 'cd apps/browser-demos && npx tsc --noEmit -p .'`.
  - Expected: PASS. A failure that needs a world artifact (an image or package) is noted for Task 9, not worked around.
- [ ] **Step 5: Commit** `Host: Delete the WebGL bridge and the kernel worker's presenters`. Push.

### Task 4: Every machine is a kgpu display machine (delete G1)

**Files:** the G1 census entries (session, hosts, app, images, packages, tests). Then:
- `packages/registry/shell/build.toml`, `packages/registry/game-import/build.toml` and `packages/registry/freeciv-browser-bundle/build.toml` (revision bumps);
- `docs-site/guide/vfs-images.md` (the feature list).

**Interfaces:**
- Produces:
  - `DemoRuntimeFeature = "framebuffer" | "kms" | "evdev-input" | "clipboard"`;
  - `constructMachineKernel(deployment)`, which always passes `gpuExecutorUrl` and a display port when the deployment serves the executor;
  - `KGPU_EXECUTOR_NOT_SERVED` and `KGPU_MEMORY_GROUP_NOT_ENABLED` are kept and apply to `kms` profiles;
  - `RETIRED_RUNTIME_FEATURE(name)`, which gives the K3 message.

- [ ] **Step 1: Write the failing tests.**
  - `retired_runtime_features_are_refused` (`demo-config.test.ts`): `kgpu-display` and `kms-gl-scanout` each fail validation with the K3 message.
  - `machine_without_executor_boots_without_gpu` and `kms_profile_without_executor_is_refused` (`kgpu-display.test.ts`).
  - `every_kms_profile_is_grouped` (`tests/package-system/source-rootfs-shell-bridge.test.ts`): every shell profile with `kms` declares `executionBackend: "memory-group"`, and none declares a retired feature.
  - `scumm_drop_on_any_machine_starts_grouped` (`tests/package-system/game-import_test.py` and `web-libs/kandelo-session/test/demo-dock-action.test.ts`).
  - `activities_have_no_machine_kind_refusal` (`image-activities` tests).
- [ ] **Step 2: Run** `scripts/dev-shell.sh bash -c 'cd web-libs/kandelo-session && npx vitest run'` and `scripts/dev-shell.sh python3 -m pytest tests/package-system/game-import_test.py`. Expected: FAIL on the new cases.
- [ ] **Step 3: Implement.**
  - Delete the features, the opt-in options, the `"kms"` display kind, the H6 refusals, the SCUMM boundary and the shell-shared-desktop notice. `shell-shared-desktop.check.ts` restores the grouped-activity check (its line 63).
  - The image builder's pin check (`build-source-rootfs-shell-image.ts`) becomes "every `kms` profile is grouped".
  - Profiles drop `kgpu-display`.
  - `live-setup.ts` stops offering `kms-gl-scanout`.
- [ ] **Step 4: Run** the session, app (`cd apps/browser-demos && npx vitest run`) and package-system suites, plus `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-display.test.ts test/kgpu-host.test.ts test/input-attach-source.test.ts test/sdl2.test.ts'`. Expected: PASS.
- [ ] **Step 5: Commit** `Session: Make every machine a kgpu display machine`. Push.

### Task 5: Retire `kandelo.kgpu.v1` and land the v2 batch

**Files:**
- The v1 census entries.
- `crates/kandelo-gl/src/{kgpu.rs,egl/*.rs,gles/*.rs}` (errno mapping; the non-blocking submit).
- `crates/runtime-core/src/dri/kgpu/{mod,queue,wait}.rs` (the flag).
- `libc/glue/kandelo-link-imports.txt`.
- `libc/musl-overlay/include/kandelo/kgpu_v2.h` (generated; moved from `crates/kgpu-stream/include/kandelo/`).
- `docs/program-extensions.md` (v1 section → "Retired"; v2's errors, flag and link allowance).

**Interfaces:**
- Produces:
  - `kgpu_v2::ERRORS` gains `INTERRUPTED: -4`, `IO_ERROR: -5`, `NOT_FOUND: -2`, `PERMISSION_DENIED: -1` and `TOO_MANY_FILES: -24`;
  - `KGPU_SUBMIT_NONBLOCK: u32 = 1 << 0` in v2's submit `flags`;
  - `linkAllowance: true` for v2.

- [ ] **Step 1: Write the failing tests.**
  - Native (`runtime-core`):
    - `v1_request_is_unknown` (604 answers `ENOSYS`, like any unassigned request);
    - `nonblock_submit_answers_eagain_where_it_would_park`;
    - `context_create_during_restart_answers_eintr_on_signal`.
  - Native (`kandelo-gl`):
    - `submit_retries_unlocked_after_eagain`: a second thread takes the lock while the first waits;
    - `errno_<name>_maps_to_<egl_or_gl_error>`, one per added errno, with the mapping the driver documents.
  - Host: `v1_importer_refused_at_admission` (`kgpu-boundary.test.ts`): a module importing `kandelo.kgpu.v1` is refused, naming the module.
- [ ] **Step 2: Run them.** Expected: FAIL.
- [ ] **Step 3: Implement.**
  - Delete v1 from the extension declarations, the kernel, the hosts, the wasm-artifact admission lists and `kandelo-gl`.
  - Retarget or delete the v1 test programs: `programs/kgpu-clear.c`, its spec and `kgpu-host.c` move to v2. `kgpu-boundary.c` keeps a v1 import only as the refusal fixture.
  - Add the errors and the flag.
  - Run `cargo xtask program-extensions` to regenerate the manifest, the host constants, the link allowance and the header.
- [ ] **Step 4: Run.**
  - `scripts/dev-shell.sh cargo test -p runtime-core -p kandelo-gl -p kgpu-stream -p wasm-posix-program-abi -p wasm-artifact --target aarch64-apple-darwin`.
  - `scripts/dev-shell.sh cargo xtask program-extensions --check`.
  - `scripts/dev-shell.sh bash scripts/check-abi-version.sh update && scripts/dev-shell.sh bash scripts/check-abi-version.sh`. The program digest is unchanged.
  - The resolver bundle rebuild and test.
  - `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-boundary.test.ts test/kgpu-host.test.ts test/kgpu-gl-link.test.ts'`.
  - Expected: PASS.
- [ ] **Step 5: Commit** `GPU: Retire kgpu v1 and finish the v2 interface`. Push.

### Task 6: The sysroot links the Rust driver (F16), and the C stubs go

**Files:** every file in K7 and K8. Then:
- `tools/xtask/src/{build_deps,local_build}.rs` (the sysroot's `cargo:kandelo-gl` input; reuse `cargo_closure.rs`, do not add a second closure walker);
- `crates/kandelo-cc/` and the script that writes its freshness stamp (find it with `git grep -l` on the stamp's name);
- `scripts/build-step-input-hash.sh` (if the sysroot hash is computed there);
- `scripts/build-programs.sh`;
- every package that depended on `kandelo-gl` (K7): its `package.toml`, `build.toml` and build script.

**Interfaces:**
- Produces:
  - The sysroot step's input list holds `cargo:kandelo-gl`, expanded by the existing `cargo_closure.rs`.
  - kandelo-cc's stamp equals `cargo xtask workspace-closure-sha --crates kandelo-cc` over its recipe.
  - `sysroot/lib/libEGL.a` and `sysroot/lib/libGLESv2.a`, which equal `crates/kandelo-gl/build-archive.sh`'s output byte for byte.

- [ ] **Step 1: Write the failing tests.**
  - `cargo test -p xtask --target aarch64-apple-darwin`:
    - `sysroot_inputs_cover_kandelo_gl_closure`: touching a file in `crates/kandelo-glsl` changes the sysroot input hash;
    - `kandelo_cc_stamp_covers_crate_closure`: touching a file in a crate kandelo-cc depends on changes its stamp (F16).
  - `scripts/test-sysroot-gl.sh` (new): after `build-musl.sh --core-only`:
    - `cmp` of both archives against the driver archive;
    - `egl.pc` and `glesv2.pc` present;
    - `sysroot64` has no `libEGL.a`;
    - `programs/kgpu-gl-link.c` links with `-lEGL -lGLESv2` and its imports pass `scripts/check-kgpu-gl-imports.py`;
    - a wasm64 link of the same source fails with "unable to find library -lEGL".
- [ ] **Step 2: Run them.** Expected: FAIL.
- [ ] **Step 3: Implement.**
  - `git rm` the three clean-room files and `scripts/build-gles-stubs.sh`.
  - Fix `libwayland-egl.c` per K8.
  - Wire `build-musl.sh`.
  - Declare `cargo:kandelo-gl` among the sysroot inputs, and derive kandelo-cc's stamp from the closure.
  - Delete the `kandelo-gl` package, `scripts/kandelo-gl-sysroot.sh` and their uses; dependents link `-lEGL -lGLESv2` normally.
  - Update `scripts/build-programs.sh` (K7).
  - Bump each touched recipe's revision.
- [ ] **Step 4: Run** the xtask tests, then `scripts/dev-shell.sh bash scripts/build-musl.sh --ensure --core-only`, then `scripts/dev-shell.sh bash scripts/test-sysroot-gl.sh`. This is a core sysroot build, not a world rebuild: announce it and check `df` first. Expected: PASS.
- [ ] **Step 5: Commit** `SDK: Link libEGL and libGLESv2 to the Rust driver`. Push.

### Task 7: Link-only programs, old-stack fixtures, the legacy runner and the census

**Files:** K4, K5 and the remaining census entries.
- Delete:
  - `packages/registry/labwc/` and its specs;
  - `packages/registry/graphics-cts/` and `packages/registry/graphics-cts-egl/` (the old-stack builds);
  - `tests/graphics/{libc,essl3-translation-check,shader-rewrite-check}/` and `tests/graphics/run-{libc-unit,egl-import-custody}.sh`;
  - `host/test/fixtures/{gles-*,egl-native-display,old-stack-gl-context}.c`, after Task 2's freeze;
  - `host/test/webgl-op-contract.test.ts`;
  - `programs/{egl_dmabuf_smoke,egl_fork_reinitialize,egl_image_ownership,egl_dri_fd_ownership}.c` if their subject is the old stack. If their subject is DRI or GBM ownership, they move to kgpu (K5 rule).
- Rename: `packages/registry/graphics-cts-kgpu/` → `packages/registry/graphics-cts/`, with its README's removal paragraph replaced by what it is.
- Modify:
  - `scripts/run-graphics-cts.sh` (no `--stack`), `tests/graphics/cts-plan.mjs`, `tests/graphics/cts-guest.ts`;
  - `apps/browser-demos/{playwright.graphics-cts.config.ts,playwright.graphics-cts-suite.config.ts,vite.graphics-cts.config.ts}`, `apps/browser-demos/test/graphics-cts-{egl,gles2}.spec.ts`;
  - `host/test/graphics-cts-kgpu-guest.test.ts` (renamed to `graphics-cts-guest.test.ts`);
  - `.github/actions/detect-change-scope/{ci-scope-paths.sh,test-ci-scope-paths.sh}`;
  - `packages/registry/wlroots/package.toml` (comment), `programs/sdl2/*`, `programs/wlcompositor/*` (relink or delete per K5), `scripts/build-programs.sh` (fixture list), `libc/glue/drm_format_info.h`;
  - the runtime-workaround entries.

- [ ] **Step 1: Write the census check** as `scripts/check-gl-switch-census.sh`: the census commands from this plan, failing on any path outside K0's allowed set. Run it. Expected: FAIL, listing what remains.
- [ ] **Step 2: Delete, rename and relink** until the check passes.
  - `scripts/dev-shell.sh bash -c 'cargo run -p xtask --target aarch64-apple-darwin --quiet -- runtime-workarounds check'` passes with the retired entries.
  - `bash .github/actions/detect-change-scope/test-ci-scope-paths.sh` passes.
- [ ] **Step 3: Run**:
  - `scripts/dev-shell.sh cargo test -p xtask --target aarch64-apple-darwin`;
  - `scripts/dev-shell.sh bash -c 'cd host && npx tsc --noEmit -p .'`;
  - the app type-check.

  Expected: PASS. Program builds wait for Task 8.
- [ ] **Step 4: Commit** `Packages: Retire the old-stack programs, fixtures and CTS builds`. Push.

### Task 8: The world rebuild (one agent-job)

**Disk estimate.** Measured 2026-12-06: 18 GiB free on `/Users/brandon`.
- **Shared cache.** A full-world root of about 300 generations measures 4.3–5.5 GiB in the shared cache today (for example `t3-ef6e4a45/.scratch/bench-develop-baseline`: 338 generations, 5.2 GiB). This branch adds:
  - a grouped variant of every side module (+15–20% each, ledger);
  - the desktops, ffplay's grouped output and dEQP.

  So expect **6–9 GiB** of new generations. In October, a global-input rebuild added about 10 GiB.
- **Worktree projection.** `local-binaries` holds 4.8 GiB for today's partial; the full projection is written beside it before the old members drop: **+4–6 GiB**.
- **Transient build trees and logs:** **3–6 GiB** at peak.
- **Cargo:** the sysroot driver build adds **about 1 GiB**.
- **Need:** about 14–22 GiB, plus the 5 GiB floor. So **start with at least 27 GiB free, which means freeing at least 9 GiB, and 12 GiB to be safe.**
- **Own sources to free first, about 6.5 GiB:**
  - cargo incremental directories under `target/`: 2.3 GiB;
  - `.scratch/validation-scratch`: 1.6 GiB;
  - superseded partial-job scratch under `.scratch/`, after copying any evidence a ledger entry cites to `.context/`: about 2 GiB;
  - the develop-footprint generations whose worktree is gone: 0.7 GiB, after removing its root record.
- **The rest** needs `./run.sh cache-gc --max-age-days 2 --apply`, which collects other worktrees' old generations. Maintainer approval is needed (M1).
- **Task 10's develop baseline** needs a further 8–12 GiB later (its cargo target and packages).

- [ ] **Step 1: Pre-checks.**
  - `git fetch origin develop`. If `origin/develop` moved past `D`, repeat Task 1 Step 5 and update `D`.
  - `git status --porcelain` shows only `tests/sortix/os-test`, `tests/libc/libc-test` and `.serena/`.
  - `git -C libc/musl status --porcelain` is empty (a dirty musl re-keys everything).
  - `df -h /Users/brandon` shows at least 27 GiB free.
  - `scripts/agent-job list --all` shows no peer full rebuild. If one is running, queue behind it with `scripts/agent-job wait --peer`.
  - Save the pre-switch root record: copy `~/.cache/kandelo/source-only/roots/2c94d250….json` to `.context/s8t8/pre-switch-root.json`.
- [ ] **Step 2: Start the job.** Announce that it is a full world rebuild.
  `scripts/agent-job start --name s8-world -- "scripts/dev-shell.sh bash -c 'git submodule update --init --recursive && ./run.sh setup --all && cargo xtask bootstrap graphics-cts && bash scripts/build-programs.sh && ./run.sh prepare-browser'"`
  - `cargo xtask bootstrap` republishes the projection (slice 7 ledger), so it runs before `prepare-browser`, which publishes the canonical products last.
  - The main session waits with `scripts/agent-job wait <id> --timeout 0` in the background. A subagent returns the job id to the parent.
  - No worktree edits until it ends.
- [ ] **Step 3: On failure,** read the log. A real build failure is fixed in its recipe or the driver, committed, and the job restarted from Step 1. A missing artifact is provisioning work.
- [ ] **Step 4: After success,** `df -h` and the job's duration go in the ledger.
- [ ] **Step 5: `every_package_rekeyed_by_switch`** (`scripts/check-switch-rekey.py`, committed). It compares `.context/s8t8/pre-switch-root.json` with the new root record: every member that links the sysroot has a new key, and the script lists any equal key with its package. Run it. Expected: PASS. Commit `Build: Check every package re-keyed at the GPU switch`. Push.

### Task 9: Native, Node and conformance-suite validation (Task 15 Steps 1–2)

Run as one agent-job, `s8-node`, at the same time as Task 10 Step 1. Neither measures time, and Task 10's build has its own worktree and target. A load-sensitive Node failure (vblank pacing, recorded) is rerun alone before it counts.

- [ ] **Step 1: The shipped-GL check**, `shipped_gl_programs_link_kandelo_gl` (`tests/package-system/shipped-gl-programs.test.ts`, new). For every program the canonical shell image installs:
  - no import of `env.host_gl_*`;
  - a program in a `kms` profile, or one in K4's relinked list that imports `kandelo.kgpu.v2`, passes `scripts/check-kgpu-gl-imports.py`;
  - every other program passes `--no-gpu` or imports only v2.

  It runs on the canonical image.
- [ ] **Step 2: Native.** `scripts/dev-shell.sh cargo test -p kgpu-stream -p kandelo-gpu-executor -p kandelo-gl -p kandelo-glsl -p runtime-core -p wasm-posix-shared -p wasm-posix-program-abi -p xtask -p kandelo-cc --target aarch64-apple-darwin`, including `replay_*`.
- [ ] **Step 3: Node.**
  - `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-*.test.ts test/dri-*.test.ts test/old-gl-refusal.test.ts test/sdl2.test.ts test/{sway,cage,foot,gtk3,libkwl,wlterm}-smoke.test.ts test/love-audio.test.ts test/grouped-side-modules.test.ts test/graphics-cts-guest.test.ts'`.
  - The session, app and package-system suites.
- [ ] **Step 4: ABI and drift.**
  - `scripts/dev-shell.sh bash scripts/check-abi-version.sh`;
  - `cargo xtask dump-abi --check`;
  - `cargo xtask check-program-baseline`;
  - `cargo xtask program-extensions --check`;
  - `bash scripts/test-resolve-binary-bundle.sh`.
- [ ] **Step 5: Conformance suites for the libc and kernel changes.**
  - `scripts/dev-shell.sh bash scripts/ci-run-test-suite.sh libc`, then `… posix`, then `… runtime-workarounds` (as agent-jobs): no new failures against the ledger's last run (libc-test 306 pass, 17 expected failures, 0 fail).
  - Sortix only from a pristine case-sensitive checkout (`KANDELO_SORTIX_SOURCE_ROOT`). Otherwise, record it as not run, with the reason.
- [ ] **Step 6: Record** the counts in the ledger. Every failure is triaged:
  - a defect of the switch is fixed in a side worktree (M6);
  - a pre-existing failure is reproduced on `D` before it is called pre-existing.

### Task 10: General benchmarks against develop (Node and browser)

- [ ] **Step 1: The baseline.**
  - Create the side worktree `.scratch/s8-develop` at `D`: `git worktree add .scratch/s8-develop <D>`.
  - Build only what the suites need, in that worktree, as an agent-job (`s8-develop-bench-build`, during Task 9):
    - `scripts/dev-shell.sh ./run.sh setup`;
    - then `cargo xtask build-deps resolve` for each suite's package that setup does not build (`erlang`, `mariadb`, `mariadb-64`, the WordPress image; take the list from `benchmarks/artifact-selection.ts`).
  - Record the sha256 of each artifact the suites resolve, on both sides (`benchmarks/artifact-evidence.ts`).
- [ ] **Step 2: Node, on a quiet machine** (no other job running). Alternate the order: develop, branch, branch, develop.
  - Develop: `npx tsx benchmarks/run.ts --rounds=3 > .context/s8t10/node-develop-<n>.json`, run in the side worktree.
  - Branch: the same command in this worktree.
- [ ] **Step 3: Browser, in the same alternating order:** `npx tsx benchmarks/run.ts --host=browser --rounds=3`. One browser run at a time.
- [ ] **Step 4: Compare:** `npx tsx benchmarks/compare.ts <develop.json> <branch.json>`, per host. Write `docs/measurements/2026-12-0x-gpu-switch-benchmarks.md`. It holds:
  - the commits and artifact hashes;
  - engine versions and spread;
  - every suite;
  - what skipped and why.

  This is a recorded comparison, not a gate. A regression above the run-to-run spread is reported to the maintainer, with the suite and size.
- [ ] **Step 5: Commit** `Docs: Measure the general benchmarks after the GPU switch`. Push. Remove the side worktree with `git worktree remove`, and remove its cache root record so its generations can be collected.

### Task 11: Browser bar on the three engines (Task 15 Step 3), one run at a time

One agent-job per engine, run in sequence (`s8-bar-firefox`, then `s8-bar-webkit`, then `s8-bar-chromium`). Each runs:
- every `kgpu-*.spec.ts` (with the reviewed replay images);
- `kandelo-kgpu-demos.spec.ts`;
- `kandelo-{modeset,sdl2,freeciv,scummvm,scummvm-wayland,cage,sway,sfwbar,love,ffmpeg}.spec.ts`;
- `activity-launcher.spec.ts`;
- both shared-desktop configs (`playwright.shell-shared-desktop.config.ts` and `playwright.canonical-shared-desktop.config.ts`);
- the `dri-*` and `gbm-native-kms` specs kept by Task 3.

- [ ] **Step 1: Firefox bar.** No `test.fail()` names slice 7 or 8 (`git grep -n -e "slice 7" -e "slice 8" apps/browser-demos/test` lists none).
- [ ] **Step 2: WebKit bar, plus the canonical-image WebKit cases:**
  - `kandelo-memory-switch.spec.ts` alone, three times;
  - `shared-desktop-startup.spec.ts` (canonical startup);
  - `activity-launcher.spec.ts`'s WordPress case on the LAMP image.

  These need the canonical products from Task 8, which is why they wait for this step.
- [ ] **Step 3: Chromium bar.**
- [ ] **Step 4: Triage.** Each failure gets a root cause (superpowers:systematic-debugging) and a fix in a side worktree. A fix that changes a build input needs M6.

### Task 12: Conformance, memory and the production footprint (Task 15 Steps 4–5)

- [ ] **Step 1: dEQP, as agent-jobs, Firefox, then WebKit, then Chromium:**
  - dEQP-GLES2 `all` on windows, except `performance` beyond its five `#000` chunks;
  - the F13 set;
  - `functional.flush_finish`;
  - the dEQP-EGL main families;
  - `functional.robustness.reset_context` last, in a fresh profile.

  The command is `scripts/dev-shell.sh bash scripts/run-graphics-cts.sh gles2 <engine> <selector>`, then `egl`. Every new Fail against slice 7's record (`docs/graphics/kgpu-conformance.md`) is triaged.
- [ ] **Step 2: Memory.** `./run.sh test browser-memory`, as an agent-job in a no-edit window (18 Playwright tests at slice 7).
- [ ] **Step 3: Production-bundle footprint sample.**
  - Build the production app with `scripts/dev-shell.sh ./run.sh build-browser --out .scratch/s8-prod`, and serve it statically.
  - Run `kgpu-display-footprint.spec.ts` against that origin on Chromium and WebKit, three samples each. Add a base-URL option to the spec if it has none.
  - Record it beside the dev-server numbers in `docs/measurements/2026-12-06-kgpu-vs-develop-footprint.md`, as a new section "Production bundle".
  - Commit `Docs: Sample the kgpu footprint from the production bundle`. Push.

### Task 13: Manual check (Task 15 Step 6)

- [ ] **Step 1:** `./run.sh browser` on the world artifacts. In Firefox, operate each shipped GL program for a minute:
  - Sway with three Foots, tiled, switching workspaces, with Freeciv inside it;
  - Cage;
  - ScummVM, played;
  - a local Freeciv game;
  - SDL2, modeset, LÖVE (SNKRX and BYTEPATH) and ffplay;
  - a SCUMM drop on the Shell computer, which is a display machine now.

  Switch between them. Repeat briefly in WebKit and Chromium.
- [ ] **Step 2:** Record what was seen in the ledger, with screenshots in `.context/s8t13/`. An agent that cannot look at the page says so, and asks the maintainer to do Step 1.

### Task 14: Docs and the PR description (Task 15 Step 7)

**Files:**
- `docs/architecture.md`:
  - delete the old-stack sections;
  - "Kernel GPU execution (kgpu)" has no v1 and no machine kinds;
  - Known gaps: close "Not in the sysroot", "Activities do not cross machine kinds" and the G1 bullets; keep "Ordinary terminals…" per M3; add K4's 1b entry; update "wasm32 only".
- `docs/browser-support.md` ("kgpu display" and the program sections);
- `docs/shared-memory-groups.md`;
- `docs/program-extensions.md` (if Task 5 left prose);
- `docs/graphics/{compatibility-v1,conformance-testing,cts-coverage-v1,kgpu-conformance}.md`;
- `docs/future-improvements.md`;
- `docs/package-management.md`;
- `docs/sdk-guide.md` (the GL libraries are the Rust driver);
- `docs-site/guide/vfs-images.md`;
- the package READMEs of the touched packages;
- the design doc's slice 8 "as built", with K0–K11, deviations and the follow-up list (M3, F3, memory, platform performance, and the open items that Task 1 left as gaps).

- [ ] **Step 1: Write the docs.** No sentence promises a later slice for something this slice removed. `git grep -n "slice 8" -- docs host web-libs crates scripts packages` lists only history.
- [ ] **Step 2: Run** `scripts/dev-shell.sh bash scripts/check-gl-switch-census.sh` and the docs-site build (`scripts/dev-shell.sh npm run docs:build`). Expected: PASS.
- [ ] **Step 3: Commit** `Docs: Record the Rust GPU switch`. Push.
- [ ] **Step 4: Rewrite PR #1839's description** with `gh pr edit 1839 --body-file .context/s8t14/pr-body.md`.
  - Sections: `## Purpose`, `## Approach`, `## Validation`.
  - No hard wraps, no AI credit, and plain prose.
  - Purpose: what Kandelo users get. Approach: the stack, by slice, in a few lines each, with the switch and versions (K1). Validation: what ran, the engines, counts, the benchmarks against `D`, the footprint, and what did not run (Task 14, the F3 soak, Sortix if skipped).
  - Title: `GPU: Replace the WebGL bridge with a kernel-owned Rust GPU stack`.

### Task 15: The curated rebase-merge

**Interfaces:**
- Consumes:
  - `V`, the validated head after Task 14;
  - `D`;
  - the group manifest `.context/s8t15/groups.toml`. Each group has a title, a body wrapped at 72 columns, and path globs; groups are ordered.
- Produces: `C`, a linear chain of about 25 commits on `D`, with `C^{tree} == V^{tree}`.

**Proposed grouping** (titles; a reviewer checks the boundaries against the build check):
1. `Docs: Design the Rust GPU driver and plan its slices`: the design doc, the slice plans and `docs/measurements/2026-11-27-kgpu-crossing.md`.
2. `GPU: Define the kgpu command stream`: `crates/kgpu-stream/`.
3. `GLSL: Add the GLSL ES 1.00 front end and ES 3.00 emitter`: `crates/kandelo-glsl/`.
4. `Executor: Add the Rust GPU executor`: `crates/gpu-executor/`.
5. `GL: Add the kandelo-gl EGL and GLES2 driver`: `crates/kandelo-gl/`.
6. `Kernel: Own GPU contexts, submission, fences, buffers and display records`:
   - `crates/{shared,program-abi,runtime-core,kernel,wasm-artifact}/` (minus groups 8, 9, 21–23);
   - `abi/`;
   - `host/src/generated/`;
   - `tools/xtask/src/{dump_abi,program_extensions}.rs`;
   - `docs/abi-versioning.md`, `docs/program-extensions.md`.
7. `Host: Run kgpu in a kernel-owned GPU worker and remove the WebGL bridge`: `host/src/` (minus group 8) and `host/package.json`.
8. `Loader: Load grouped side modules through translated variants`:
   - `host/src/dylink.ts` and the loader's other files;
   - `crates/runtime-core/src/side_module_variant.rs` and the loader's TLS files;
   - `libc/` loader changes.
9. `Translator: Resolve grouped memory accesses on a fast path`: `crates/shared-memory-instrument/`.
10. `SDK: Link libEGL and libGLESv2 to the Rust driver`: `libc/`, `scripts/build-musl.sh`, `crates/kandelo-cc/`, the SDK image scripts.
11. `Packages: Derive grouped variants of side modules`: the resolver and local-build files in `tools/xtask/`, `scripts/package-build-*`.
12. `Session: Construct kgpu display machines`: `web-libs/kandelo-session/`.
13. `App: Show kgpu displays and their device state`: `apps/browser-demos/pages/`, `apps/browser-demos/src/`, `apps/browser-demos/vite.config.ts`.
14. `Packages: Run Cage and Sway on kgpu`: `packages/registry/{wlroots,cage,sway,sfwbar,foot}/`.
15. `Packages: Run the GL demos and games on kgpu`: `packages/registry/{modeset,sdl2-demo,freeciv,scummvm,love,ffmpeg,sdl2,libudev-zero,game-import,…}/`.
16. `Images: Make the shell computers kgpu display machines`: `packages/registry/shell/`, `images/`.
17. `CTS: Run dEQP on the Rust driver`: `packages/registry/graphics-cts/`, `scripts/run-graphics-cts.sh`, `tests/graphics/cts*`, the graphics Playwright configs.
18. `Tests: Exercise kgpu on Node`: `programs/`, `host/test/`.
19. `Tests: Exercise the GL computers in browsers`: `apps/browser-demos/test/`, the remaining Playwright configs.
20. `Tests: Replay recorded kgpu streams against reviewed images`: `tests/graphics/replays/`, `scripts/record-kgpu-replays.sh`.
21. `Input: Drop unchanged absolute values and empty frames`: its runtime-core file, if separable.
22. `Host: Make host file writes wait for journal compaction`: its files, if separable.
23. `Procfs: Serve /proc/PID/comm`: its files, if separable.
24. `Runtime workarounds: Record and retire the GPU stack's engine defects`: `tests/runtime-workarounds/`.
25. `Bench: Compare grouped and ordinary CPU work`: `benchmarks/`.
26. `Docs: Record the Rust GPU stack`: every remaining doc, `docs/measurements/`, `docs-site/`, READMEs, and the remainder (`.github/`, `scripts/` not claimed above).

Groups 21–23 merge into group 6 or 7 if their files are shared. The last group takes every remaining path, so the union is total.

- [ ] **Step 1: Write the manifest and the builder,** `.scratch/s8-curate/curate.py` (not committed; disposable). For k in 1..N it:
  - takes `D`'s tree and adds `V`'s blobs for every path matched by groups 1..k, and the removals of paths deleted in `V`, through a temporary index;
  - writes the commit with `git commit-tree`, parent k−1, the group's message, and author and committer `Brandon Payton <brandon@happycode.net>` with dates set to the time of curation.

  The builder refuses a path matched by two groups, and a final tree whose hash differs from `V^{tree}`.
- [ ] **Step 2: The per-commit build check,** in a side worktree, `.scratch/s8-curate/wt`: `git worktree add --detach`, then `git -C <wt> switch --detach <commit>` per commit. For each commit:
  - `cargo check --workspace --target aarch64-apple-darwin`;
  - `cargo check -p kandelo --target wasm32-unknown-unknown` (the kernel);
  - the guest crates as their build scripts build them: `crates/kandelo-gl/build-archive.sh` (the `wasm32-unknown-kandelo` spec) and `crates/gpu-executor/build-wasm.sh`, from the commit where each first appears;
  - `npx tsc --noEmit` for `host`, `web-libs/kandelo-session` and `apps/browser-demos`;
  - on commits that touch `abi/` or `crates/shared`, `cargo xtask dump-abi --check`.

  A failing commit moves the offending paths to a later group, and the builder reruns. "Each builds" means these checks (M2). Package and image builds run only for the final tree, which is `V`'s, so Task 8 and the validation apply to it unchanged.
- [ ] **Step 3: Verify.**
  - `test "$(git rev-parse C^{tree})" = "$(git rev-parse V^{tree})"`.
  - `git log --format='%an <%ae>|%cn <%ce>' D..C | sort -u` prints only `Brandon Payton <brandon@happycode.net>|Brandon Payton <brandon@happycode.net>`.
  - `git log --format=%B D..C | grep -i -E "co-authored-by|generated with|claude|codex"` prints nothing.
  - `git rev-list --merges D..C` is empty.
  - Every body line is 72 columns or less, except tables, code and URLs.
- [ ] **Step 4: Back up and push.**
  - Push `V` to `origin t3/finish-gles3-webgpu-compat-uncurated` (M8).
  - Tag `V` locally as `s8-validated`.
  - Then `git push --force-with-lease=t3/finish-gles3-webgpu-compat:<V> origin C:t3/finish-gles3-webgpu-compat`.
  - Check that PR #1839 shows about 25 commits and the same files-changed count as `git diff --stat D V`.
- [ ] **Step 5: Record** `C`, `V`, `D` and the tree hash in the ledger and the PR's Validation section ("the curated head's tree equals the validated tree <hash>"). Ask the maintainer whether to mark the PR ready.

## Run order and wall time

1. Task 1 browser runs, on the current partial; Firefox, then WebKit.
2. Tasks 2–7: code and native or Node tests only; one kernel-only rebuild in Task 3.
3. Task 8: the world rebuild, the longest step. The last partial took 1.5 h; a world rebuild is expected to take 4–6 h on this machine.
4. Task 9 (Node) runs alongside the Task 10 Step 1 baseline build.
5. Task 10 Steps 2–3, the benchmarks on a quiet machine.
6. Task 11's three bars, in sequence.
7. Task 12: the dEQP jobs (the longest browser work), then browser-memory, then the production footprint.
8. Task 13 (manual).
9. Tasks 14 and 15.

Defect fixes are written in side worktrees during steps 4–8 and cherry-picked in a no-job gap.

## Decisions that need the maintainer

- **M1. Disk.** About 12 GiB must be freed before Task 8.
  - About 6.5 GiB comes from this worktree.
  - The rest needs `./run.sh cache-gc --max-age-days 2 --apply` over the shared cache.
  - Task 10's develop baseline needs 8–12 GiB more after that.
  - Approve cache-gc, or name what else may be removed.
- **M2. What "each commit builds" means for the curated history.**
  - *Default:* compile checks per commit (Task 15 Step 2), with full package and image builds only for the final tree, which equals the validated one.
  - *Alternative:* a world rebuild per commit, about 25 × 4–6 h, which is not practical.
- **M3. GL from an ordinary terminal** (slice 7 Task 0 correction 11, never run). After the switch, every machine is a display machine, but a GL program typed in an ordinary terminal still fails with the driver's `EOPNOTSUPP` line. The old stack ran it on ordinary machines, so this is a user-visible loss.
  - *Default:* a follow-up, documented as a Known gap.
  - *Alternative:* implement exec admission into a group in this PR, as a new task before Task 8, in runtime-core with Node and browser tests.
- **M4. labwc.** *Default:* delete the package (not shipped, retired from the gallery, specs skipped). *Alternative:* relink it and keep its specs skipped.
- **M5. The non-blocking-submit flag in v2.**
  - *Default:* include it. After v2 ships, adding it needs v3.
  - *Alternative:* drop it, and keep the documented park under the driver lock.
- **M6. Fixes found during final validation.** *Default:* a fix that changes a build input triggers a targeted rebuild (`./run.sh build <pkg>` or `build kernel` plus `prepare-browser`) and a rerun of the affected runs only, recorded as such. *Alternative:* record the defect in the PR and leave the fix for a follow-up.
- **M7. The develop freeze.** *Default:* the PR lands on `D`. If `develop` moves before the merge, rebasing the curated chain onto the newer `develop` and rechecking each commit's build check is a new step, which the maintainer requests at merge time.
- **M8. The uncurated history backup.** *Default:* push it to `t3/finish-gles3-webgpu-compat-uncurated` on origin before the force-push, and delete it after the PR merges. *Alternative:* keep only a local tag.
- **M9. Retired image features.** *Default:* refuse `kgpu-display` and `kms-gl-scanout` by name (K3). That breaks a user-built `?vfs=` image that declares `kms-gl-scanout`, a feature `develop` has published. *Alternative:* accept `kms-gl-scanout` as a no-op with a console warning. That contradicts the "no claim the platform does not honour" rule in `demo-config.ts`.

## Follow-ups this slice records and does not do

- The WebKit Service Worker soak (F3).
- Memory: WebKit group backing, Workers, the GPU worker's size.
- Platform performance: the grouped translator and the grouped syscall round trip.
- The measured Sway account against develop (slice 7 Task 14).
- M3, if deferred.
- The libwayland-egl resize deferral and ARGB fronts.
- `/dev/dsp` sharing (F7).
- The guest defects in F2: `read -t` on a FIFO; Ctrl+C to a `read -rsn1` loop; `/usr/bin/clear` `ENOEXEC`.
- Any Task 1 item left as a gap.

## Deviation notes (recorded during implementation)

- **Task 6, controller ruling 1: the driver archive is part of the core sysroot.** `scripts/build-musl.sh` builds `crates/kandelo-gl/build-archive.sh --out` in its wasm32 core path (step 9b), `--core-only` and `--ensure` included, and installs it as `libEGL.a` and `libGLESv2.a` with `egl.pc` and `glesv2.pc` before the core is published. The plan's Step 4 runs `--core-only`, and a fresh worktree's sysroot must link GL programs with no further step. The output receipt (`scripts/musl-output-state.mjs`) records the four files. `scripts/musl-input-hash.mjs` folds in the driver's key from the existing helper (`cargo xtask workspace-closure-sha --crates kandelo-gl --recipe crates/kandelo-gl/build-archive.sh`), the target spec and the pkg-config writer, with no crate file listed. `build-archive.sh` keeps only its `--out` mode: nothing links `local-binaries/libkandelo_gl.a` any more.
- **Task 6: the closure covers the workspace's non-graph inputs.** `cargo_closure_paths` now adds the root `Cargo.toml` (release profile), `Cargo.lock` (registry versions, e.g. kandelo-glsl's libm) and `rust-toolchain.toml` beside `.cargo/config.toml`, so the kandelo-cc stamp keeps the coverage its hand list had. Every `cargo:` key moves once, inside the world rebuild.
- **Task 6, controller ruling 2: kandelo-cc's stamp.** `scripts/build-kandelo-cc.sh` stamps `workspace-closure-sha --crates kandelo-cc --recipe scripts/build-kandelo-cc.sh` (xtask run from the driver's own target directory, so a stale driver called as rustc's linker cannot wait on the outer build's lock). `sdk/src/kandelo-cc-inputs.sh` is deleted. Computing the key takes about a second, too slow for every SDK tool run, so `sdk/src/kandelo-cc.sh` compares a content witness over the paths the key reads (`workspace-closure-sha --list`, recorded beside the driver; `sdk/src/kandelo-cc-witness.sh`) and asks for the key again only when the witness moved. The package keys take the same closure: `GLOBAL_PACKAGE_TOOLCHAIN_INPUTS` names `cargo:kandelo-cc` in place of the driver's two hand-listed paths, which missed `crates/stack-check` and `crates/wasm-artifact`.
- **Task 6: the closure includes dev-dependencies.** `cargo:kandelo-gl` reaches `crates/gpu-executor` and `cargo:kandelo-cc` reaches `crates/fork-instrument` through `[dev-dependencies]`, so an edit to either re-keys every SDK package. Excluding dev-dependencies from the closure walker would change every `cargo:` consumer; it is recorded as a follow-up, not done here.
- **Task 6: `scripts/build-programs.sh`** drops the header-based auto-append of the GL archives instead of keeping it for non-kgpu programs; GL fixtures name `GL_ARCHIVES` (the sysroot's two archives) explicitly.
