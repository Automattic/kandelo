# Rust GPU slice 5: completion, fences, presentation and KMS, EGL on GBM and Wayland — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** kgpu work retires when the GPU has finished it, and kernel fences, `glFinish` and EGL syncs follow from that. The GPU worker owns presentation: KMS scanout of GPU and CPU buffers, gamma, cursor and the vblank clock, all ordered behind rendering in the one ring. `kandelo-gl` gains EGL window surfaces on GBM and Wayland, and dma-buf EGLImages shared between processes through kernel BOs. A WebGL context loss no longer ends kgpu for the run.

**Architecture:**
- **Completion.** The executor answers a submit with no completion at once. It inserts one WebGL fence per pump batch and reports `Retired` when that fence signals.
- **Error checks.** The WebGL 2 backend drains `getError` once per context run, before any other context's work, instead of after each call.
- **Readbacks.** The GPU worker stops writing guest memory. Readbacks travel as transferred buffers, and `KgpuHost` writes them before it hands the kernel the retirement that covers them.
- **The device's own records.** The kernel queues device records in the same outbox as submissions: BO create and destroy, and KMS display effects. The executor keeps a device BO table and a presenter. The GPU worker's vblank clock reports `Vblank` completions, and the kernel latches flips, events and out-fences from them.
- **Fences.** Kernel fences gain a kgpu source.
- **Platforms.** The guest driver reaches GBM and Wayland windows through the existing private hooks of `libgbm` and `libwayland-egl`, unchanged.

**Tech stack:** Rust no_std (`kandelo-gl`, `kgpu-stream`, `gpu-executor`), `runtime-core` and `kernel`, `wasm-posix-shared`, TypeScript GPU worker and `KgpuHost` (`host/src/kgpu`), WebGL 2, Vitest, Playwright, and dEQP-GLES2 and dEQP-EGL `--stack kgpu`.

**Spec:** `docs/plans/2026-11-27-rust-gpu-driver-design.md`. These sections apply:
- "Presentation and KMS", "Fences", "Kernel–executor protocol", "Threads and fork";
- "Delivery slices" item 5, and the slice 2 and slice 4 as-built notes that hand work to slice 5.

The slice 1–4b plans and ledgers hold rulings R1–R22, S1–S17b, E1–E13 and F1–F12. The current behavior is described by:
- `docs/architecture.md` "Kernel GPU execution (kgpu)", with its Known gaps;
- `docs/program-extensions.md` "GPU command submission version 1";
- `docs/graphics/kgpu-conformance.md`.

These are the authorities, at registry.khronos.org:
- EGL 1.5 (§3.5.1 window surfaces, §3.8 synchronization, §3.9 `eglSwapBuffers`, §3.10);
- EGL_KHR_platform_gbm, EGL_KHR_platform_wayland, EGL_KHR_image_base, EGL_EXT_image_dma_buf_import(_modifiers), EGL_KHR_fence_sync, EGL_KHR_wait_sync, EGL_ANDROID_native_fence_sync and EGL_EXT_create_context_robustness;
- GL_OES_EGL_image and GL_EXT_robustness;
- OpenGL ES 2.0.25 §5.1 (`glFinish`);
- WebGL 2.0 §5.15 (sync objects: status changes only between tasks).

For KMS, fences and BOs, the authority is the Linux DRM uAPI as `docs/architecture.md` "DRM/KMS" and "Explicit synchronization" already implement it.

## Rulings carried into this slice

- **F13. `glFinish` and submission retirement wait for GPU completion (ES 2.0.25 §5.1).** Today a submission retires when the executor has issued it to WebGL, so `glFinish` returns early. dEQP's performance calibration then queues huge backlogs, and Chromium 153 lost its WebGL context 150 s and 300 s after the last case of `performance.blend#000` and `performance.texture#000`. WebKit's `stress.draw` failed after a loss that followed the same backlog. Fences from completions fix this (Task 1). Task 1 reruns `performance.blend#000` and `performance.texture#000` on Chromium, and `performance.texture#000` then `stress.draw` in one WebKit browser. Task 11 repeats them.
- **F14. One `getError` drain per context run, not one check per call.** The WebGL 2 backend reads `getError` after every uniform upload and draw. That check is the isolation guard between kgpu contexts sharing one WebGL context, and it is 89–98% of a draw's cost: 14–64 µs (`docs/measurements/2026-11-29-kgpu-draw-crossing.md`).
  - Slice 5 replaces it with one drain per context run, before another context's work, with the deferred error attributed to the run's position in the streams (Task 3).
  - It is measured before and after on Firefox, WebKit and Chromium with `apps/browser-demos/test/kgpu-crossing-bench.spec.ts`.
  - One context's refused call must never be reported to another.
  - A refused call must not leak another context's data before its check runs (G4). Four guards close the gaps that per-call checks used to cover:
    - the backend's binding cache is cleared after a failed check;
    - the backend binds null for every binding point at each context switch;
    - a run's readbacks are held until its check passes;
    - a faulted run's writes to listed BOs are zeroed before anything else runs.
- **R21/R22 (the browser terminate race) close in slice 5, in Task 2.** In browsers the device reset runs as soon as `Worker.terminate()` returns, while the worker may still be writing a readback into frames the reset releases.
  - Slice 5 closes it rather than slice 6 because Task 4 adds automatic restart, which makes resets routine instead of terminal.
  - The fix removes the race at the root: the GPU worker never writes guest memory (ruling G5), and a failed session's ports are closed, so a worker that outlives `terminate()` has nowhere to write.
- **WebGL context loss is handled in slice 5 (Task 4), not deferred.** Presentation now depends on the GPU worker, so a loss that ended kgpu for the run would also blank the display for the machine's life.
  - Task 4 adds kernel-decided automatic restart.
  - BOs are re-created with zeroed contents, as a Linux GPU reset loses VRAM.
  - The display state is replayed to the new executor.
  - Reset status reaches the guest through `GL_EXT_robustness` and `EGL_EXT_create_context_robustness` (ruling G6).
- **Executor errno reaches the guest in Task 4.** The new `KGPU_OP_CONTEXT_STATUS` returns the executor's errno and a reset class. The driver names that errno in its loss diagnostic and maps it to the reset status. This closes the "Lost-context status" known gap.
- **wasm64 GL is an accepted initial limitation** (maintainer decision 2026-11-28). GL on the new stack is wasm32 only.
- **Browser-first.** Engines run in the order Firefox, WebKit, Chromium. Node keeps the null backend and gets the display and vblank path over it (ruling G13).
- **Repository rules.**
  - Every build and test goes through `scripts/dev-shell.sh`.
  - One vitest or Playwright run at a time. Runs over 10 minutes go through `scripts/agent-job start`. A subagent does not wait on whole-tree builds.
  - Never `git stash`, `git reset --hard` or `git checkout -- <path>`. Stage explicit paths.
  - Commit titles are `Area: Purpose`, with bodies wrapped at 72 columns.
  - Host target triple: `aarch64-apple-darwin`.
  - No world builds, `prepare-browser`, `setup --all` or the whole host suite. Stop if free disk falls below 5 GiB.

## Scope decisions for this slice (G0–G13)

- **G0. One slice, three parts.** Each part ends green and can be reviewed alone, but the three merge together in the batch PR (see G7's single version bump):
  - **Task 0** settles the weak-link question (G12) before anything depends on it.
  - **5a, Tasks 1–4:** completion, error checks, readback transport, loss and restart.
  - **5b, Task 5:** fences.
  - **5c, Tasks 6–10:** BOs, display (8a kernel and ring, 8b presenter and sink), GBM and Wayland.

  Task 11 is the slice's validation.
- **G1. A kgpu display machine is opted into at construction, until slice 8.** A machine built with a GPU display is a kgpu display machine (`BrowserKernelOptions.gpuDisplay = { port: MessagePort }`, which needs `gpuExecutorUrl`, or `NodeKernelHostOptions.kgpuDisplay = {}`).
  - The kernel learns it from the new `kernel_kgpu_set_display(1)` at init.
  - On such a machine, `DRM_IOCTL_WPK_CREATE_GPU_BO` makes kgpu BOs, KMS display effects go into the kgpu outbox instead of the `host_kms_*` imports, and vblanks come from the GPU worker.
  - On such a machine `attachKmsCanvas` throws, and a `kmsAttachBitmapRelay` option is refused at construction: "a kgpu display machine presents through gpuDisplay".
  - Old-stack GL is refused on such a machine. Every kernel path that would call `HostIO::gl_create_context` answers `ENODEV` and writes one named diagnostic: `kandelo: old-stack GL is not served on a kgpu display machine (pid <p>)`. Without that refusal, old-stack GL would fail piecemeal on kgpu BOs.
  - Every other machine, including today's kgpu test machines that pass no display, keeps the old GPU tier and the kernel worker's presenters unchanged.
  - Slice 8 makes every machine a kgpu display machine and deletes the other branch. This follows the `--stack kgpu` precedent. It is a per-machine device choice that exists only on the integration branch, not a runtime fallback (Open decision 1).
- **G2. Presentation goes through ImageBitmaps, relayed by the kernel worker.**
  - The display is the default framebuffer of the GPU worker's own WebGL 2 canvas. kgpu surfaces are all framebuffer objects, so the default framebuffer is free for it. The canvas is resized to the display size `KgpuHost` reports.
  - Each presented frame is `transferToImageBitmap()`'d and posted on the session port.
  - `KgpuHost` relays it to the embedder's `gpuDisplay.port`. There, `attachKgpuDisplaySink(canvas, port)` (new, `host/src/kgpu/display-sink.ts`) shows it with a `bitmaprenderer` context and acknowledges it.
  - At most one frame is unacknowledged, and the presenter skips frames rather than queue them.
  - Why not transfer the page canvas into the GPU worker: a canvas whose control moved into a worker dies with that worker, and the display must survive reset and restart (G6). The relay also lets the kernel worker drop a failed session's frames (G5).
  - The embedder modes `2d`, `webgl2`, `webgl2-scanout` and bitmap do not exist on a kgpu display machine. One presenter, in the executor, shows CPU and GPU buffers (Open decision 3).
- **G3. Retirement means GPU completion (F13).**
  - At the end of each pump the executor makes one backend fence (WebGL `fenceSync`) covering every submit run since the last one.
  - The shell polls fences between tasks: after each pump, at each vblank, and on a `setTimeout(…, 1)` chain while any fence is pending. WebGL updates sync status only between tasks.
  - `ge_poll` reports `Retired` for the highest seqno per context of each signaled batch, in batch order.
  - **Batches ending in a synchronous readback retire at once, with no fence.** That is a batch whose last executed command is a `ReadPixels`, a `BufferRead`, or an internal `read_rgba8` that ends a stream. WebGL's synchronous read has then returned, and every other consumer of GPU results is either ring-ordered or a readback itself. So `glReadPixels` round trips pay no task hop.
  - Task 1 measures, per engine, how long a worker without `requestAnimationFrame` takes to see a fence signal.
  - Pins and the driver's held streams stay until then. Swap throttling (G11) bounds how much a program can queue (Open decision 6).
  - Control records (create, destroy, BO and display records) still answer at once.
- **G4. One error drain per context run (F14).**
  - The executor calls `Backend::check()` when the next record names a different context, before the presenter draws, before `ge_flush` returns, and after any call whose result the executor branches on.
  - `check()` loops `getError` until `NO_ERROR`, at most 16 times, so no second flag survives into another context's run. A 17th error is itself a fault.
  - A non-`NO_ERROR` result faults the run's context: `OUT_OF_MEMORY` gives `ENOMEM`, anything else `EPROTO`, and a lost renderer `EIO`. The fault comes with a diagnostic naming the context, the first and last seqno of the run, and the command indices where the run started and ended.
  - Submits of that context after the refused call, inside the same run, are not retired. They answer `ContextLost`.
  - Immediate checks stay only where the executor branches on the result: the blit-attach probe that falls back with `ENOTSUP`, program creation, and reads.
  - **Nothing a refused call taints may escape before the check (review C1).** The WebGL 2 backend caches the bindings GL holds (`held`). A refused bind leaves that cache naming a binding GL never made, so later calls in the run could use another context's object. So:
    - **The cache is cleared.** After a failed check the backend clears `held`, so the next call rebinds everything.
    - **Null bindings at a context switch** (Task 3). When the backend begins a different context's work, it binds null at every binding point the previous context used: program, vertex array, framebuffers, renderbuffer, buffers, and each unit's textures. A refused bind therefore leaves nothing of another context bound, only null.
    - **Readbacks wait for the check.** The shell holds a run's readback payloads and posts them (G5) only once the run's check passes. A fault drops them.
    - **Zero on fault (Task 7).** The executor records each WRITE-listed BO that a command of the run wrote: a draw or clear into a window surface or an EGLImage sibling target, and an upload or copy into a sibling. When a check fails, it zeroes each of them, in a device run, before any other context's work, the presenter or a readback post, then faults the context.
      - Contents after a fault are undefined, as after a Linux GPU reset. Zero is the value chosen.
      - Nothing a run writes is visible to anyone else before its check: the check comes before another context's commands and before the presenter draws, and readbacks wait for it. So zeroing at the check is enough, and no command needs a check before it.
      - This follows Linux, where isolation comes from per-process GPU memory and fence errors, not from checks on each draw.
  - **Device work has its own run (review I1).** `BoCreate` storage, display uploads and presents, and fence insertion, polling and deletion belong to no context. Each runs as a "device run", with `check()` before (closing the previous context's run) and after. A failure in a device run faults the device: the GPU worker reports itself failed, and the device is reset (G6). It is never charged to a context.
  - `GpuWorkerInit.checkEachCall` (default false) restores a check after every call, for attribution when debugging. It changes only how precisely a refusal is located, never which context faults.
- **G5. The GPU worker never writes guest memory (R21/R22).**
  - `ReadPixels`, `BufferRead` and every other WRITE-buffer result goes into a fresh `ArrayBuffer`, posted on the session port as `{type: "readback", context, seqno, buffer, offset, bytes}` with the buffer transferred. Posting waits for the run's check (G4).
  - Each `Retired` completion carries in `aux` the session's cumulative count of readback messages posted before it.
  - `KgpuHost` keeps the extents of every forwarded submit that has WRITE entries. It writes each payload at those extents, and delivers a completion only once it has received `aux` payloads.
  - The worker still reads guest memory (stream copies, uploads, CPU scanout). A worker that outlives `terminate()` can therefore read, but every output it has (rings, port, display relay) belongs to a session the kernel worker has closed.
  - Node uses the same transport, for parity.
- **G6. Loss, status and restart.**
  - **Kernel status.** The kernel stores each lost context's executor errno and a reset class: `KGPU_RESET_GUILTY = 1` for a fault of that context, `KGPU_RESET_UNKNOWN = 3` for a device reset or lost renderer. `KGPU_RESET_INNOCENT = 2` is defined but never produced: isolation means one context's fault changes no other.
  - **Restart policy, in Rust.** `kernel_kgpu_reset()` now returns a restart delay in ms, or -1 to stay down: 100 ms if this is at most the third reset in the trailing 60 s, else -1. `KgpuHost` obeys it, and `BrowserKernel.restartGpu()` and `NodeKernelHost.restartGpu()` expose the manual restart.
  - **Restart replays device state.** A new executor first receives `BoCreate` for every live kgpu BO (contents zero, as VRAM lost on a Linux GPU reset), then the current display state. While the device is down, `KgpuHost` runs the kernel worker's `VblankClock` in timer mode with no presentation, so flips, events and `WAIT_VBLANK` keep completing.
  - **Guest robustness.** The driver exposes `GL_EXT_robustness` (the ES 2.0 extension, not `GL_KHR_robustness`; Open decision 4) and `EGL_EXT_create_context_robustness`.
- **G7. Versions.**
  - **The guest extension.** A new program extension module, `kandelo.kgpu.v2` with import `__kandelo_kgpu_v2`, is defined once, in Task 4, by the table in Task 4. Ops a later task implements answer `-95` until that task lands, and v2 is frozen when the branch merges.
  - **v1 stays.** `kandelo.kgpu.v1` stays served, unchanged, until slice 8 retires it with the sysroot switch. Retiring it now would change the sysroot's `<kandelo/kgpu.h>` and re-key every package (Open decision 2).
  - **The v2 header** (`kgpu_v2.h`) is generated next to `kgpu_stream.h` in `crates/kgpu-stream/include`, outside the sysroot.
  - **No link allowance for v2 (review I5).** `__kandelo_kgpu_v2` is kept out of `libc/glue/kandelo-link-imports.txt`. `libc/glue` is a build-input digest (`build_deps.rs`), so adding it would re-key every package. `cargo xtask program-extensions` gains a per-extension `link_allowance: bool`, false for v2.
    - The Rust driver names the import's module explicitly (`#[link(wasm_import_module = "kandelo.kgpu.v2")]`), and Task 4's `kgpu-gl-link` check proves wasm-ld accepts it with the allowance unchanged. If wasm-ld refuses it, stop and report.
    - Slice 8 adds v2 to the allowance in its world rebuild.
  - **Kernel-host version.** `HOST_ADAPTER_VERSION` goes from 42 to 43 once, in Task 1. Later kernel-host changes on this branch extend 43 and its history line.
    - One bump is correct because parts 5a–5c merge together in the batch PR (G0), so no build between them ships.
    - If the parts were ever merged separately, each would need its own bump.
  - **The kernel–executor protocol.** `KGPU_PROTOCOL_VERSION` goes from 1 to 2 once, in Task 1, which defines every v2 record. Record kinds a later task implements are refused as `EPROTO` faults until then.
  - **The command stream.** `KGPU_STREAM_VERSION` is bumped per task that adds ops, as before: 17 in Task 7 (BO surfaces and siblings), 18 in Task 9 (the RGB8 `SurfaceCreate` format and `COPY_FLIP_Y`).
  - **Unchanged.** `ABI_VERSION` (56) and the program digest do not change.
- **G8. kgpu fences.**
  - A kgpu fence is pending until its submission retires. The created-signaled rule of D-17 does not apply.
  - It is satisfied by ring order for executor consumers only. A display record, or a later submission, queued after the fence's submission never waits for it. Every other consumer (`poll`, `sync_file`, sync-object waits, the CPU) waits for retirement.
  - A submission whose BO entries carry unsignaled fences from any other source parks the submitting thread before it commits. The wait is interruptible (ruled 2026-11-30 from Task 6 review I2, replacing "uninterruptible, as in `dri/implicit_sync.rs`"): nothing commits before the park, so a caught signal ends it with `EINTR` and the driver re-issues the request, as `drmIoctl` does, matching Linux's `dma_resv_wait_timeout(intr=true)`.
    - **Why park rather than queue.** That file's reason, "no queue in which a job could wait", does not apply to kgpu, which has a queue. The reason here is that a committed submission takes its place in the device's single FIFO outbox, so holding one back would stall every context and every display record behind it.
    - **Why it cannot deadlock (review M6).** On a kgpu display machine, the only fences of another source that can be pending are KMS out-fences. Sync objects attach only signaled stubs, and old-stack host GL fences cannot exist, since old-stack GL is refused there (G1). A KMS out-fence is completed by a vblank: from the GPU worker, or from the timer fallback while the device is down (G6). Neither depends on any guest thread.
    - Task 8a tests an out-fence wait while the device is down.
  - `eglWaitSync` on a kgpu fence returns at once (ring order). On an imported foreign `sync_file` it waits on the CPU, which can only delay work, never reorder it.
- **G9. kgpu BOs.**
  - **Formats.** A kgpu BO is device storage of one of four fourccs: `ARGB8888` and `ABGR8888` as WebGL `RGBA8`, and `XRGB8888` and `XBGR8888` as `RGB8`, so sampling one reads alpha 1. Any other fourcc is `EINVAL`: libgbm then fails a required GPU allocation, as it does today without a renderer.
  - **Device-only BOs (review I3).** `BoTier::is_device_only(self) -> bool` is true for `GpuTexture` and `Kgpu`. Every existing `== BoTier::GpuTexture` test that means "has no CPU storage" uses it, each with a test. Today those are:
    - `syscalls_owned.rs:1043` and `:1205`;
    - `syscalls.rs:2230`, `:2424` (the ADDFB2 offset rule), `:13366` and `:13467`;
    - `ioctl_kms.rs:1212`.

    The tests that mean "backed by old host GL" (`syscalls.rs:2851–2857`, image export and import) refuse `Kgpu` with `EINVAL`.
  - **Layout.** Storage is top-row-first, as DRM buffers are: texel row 0 is the image's top row for every consumer.
  - **Submissions list their BOs.** A submission names the BOs it uses in its buffer table, as a Linux execbuffer does. A stream may touch a BO-backed object only in a submission that lists that BO, else `EACCES` faults the context.
  - **Siblings.** An EGLImage sibling texture gets a WebGL sampler object of its own, so each GL texture keeps its own parameters while the siblings share one WebGL texture.
  - **Window surfaces render directly into the frame's BO, as Mesa does** (maintainer decision 2026-11-30). There is no private window storage and no copy at swap.
    - **How the driver gets the buffer.** Traced through the G12 hooks, both platforms hand out each frame's buffer through the "prepare" hook, which reserves a free GPU-tier slot of the window's GBM ring.
      - **GBM.** `_wpk_gbm_window_acquire` takes the window lease and gives the "back" frame. `_wpk_gbm_window_prepare` reserves a slot other than that back, the current front and every locked slot, and gives its frame. `_wpk_gbm_window_finish(lease, 1)` makes it the front that `gbm_surface_lock_front_buffer` returns (`libgbm_stub.c` `_wpk_gbm_window_acquire`/`_prepare`/`_finish`).
      - **Wayland.** `_wpk_wlegl_acquire` gives the allocation's back frame. `_wpk_wlegl_prepare_present` reserves a front through `_wpk_gbm_window_prepare` on the window's GBM ring, dispatching the private queue while every front awaits `wl_buffer.release`. `_wpk_wlegl_finish(lease, 1)` locks it, wraps it as a `zwp_linux_dmabuf_v1` buffer, then attaches and commits it (`libwayland-egl.c`).
    - **When the driver reserves it.** The first command of a frame that needs the window's color buffer reserves that frame's buffer: a draw, clear, read or copy with the default framebuffer bound, or `eglSwapBuffers` itself. The driver then renders straight into it. `eglSwapBuffers` submits, then calls the finish hook, which hands the buffer over. Nothing is copied.
    - **The idle back.** The acquire hook's back frame is never rendered to. It is the window's stable identity:
      - binding the window requires that BO in the submission's buffer table, as the authority to use it;
      - it keys the window's depth and stencil (below).

      Each window therefore keeps one idle GPU BO, which is the cost of using the hooks unchanged.
    - **No free slot.** If the prepare hook finds no free slot (`EBUSY` on GBM), commands that need the color buffer are skipped. The driver retries at each such command, and `eglSwapBuffers` fails with `EGL_BAD_ALLOC` (Review focus 2). On Wayland the prepare hook itself dispatches until a release frees a front.
    - **A Wayland resize mid-frame is dropped.** libwayland-egl refuses `wl_egl_window_resize` while a frame is reserved (`w->active`; `wl_egl_window_resize` returns without effect), so a resize between a frame's first draw and its swap is lost. Mesa applies it to the next frame. This is a recorded boundary of the unchanged hook (Open decision 7).
    - **Depth and stencil are per surface.** They are device storage keyed by (the window's idle back BO, depth bits, stencil bits): one depth and stencil buffer per window, sized to its allocation, attached beside whichever frame BO is current.
      - Why not per frame BO: the color BO rotates through up to three slots, so keying by it would triple the memory. EGL leaves ancillary buffers undefined after a swap anyway.
      - A Wayland resize makes a new allocation, with a new idle back, and so new depth storage of the new size.
      - Keying by a kernel BO id keeps the storage device-global with no new naming, and the key needs the same listing authority.
  - **Y-flipped rendering into window surfaces.** DRM buffers are stored top row first, which is upside down for GL's window coordinates. The driver renders flipped whenever the draw framebuffer is a window surface (the default framebuffer with a window surface current), so the frame reaches KMS and compositors the right way up, with no copy. Every obligation is the driver's lowering, and Task 9 owns them with a native test each:
    - **Clip space.** The emitted vertex wrapper, which already exists for F11, multiplies `gl_Position.y` by `_gFlip.x`.
      - `_gFlip` is a driver uniform (a highp vec4: `(1, 0, 0, 0)` unflipped, `(-1, H, 0, 0)` flipped, with H the surface height) chosen per draw by Rust.
      - A uniform rather than a second shader variant, because it is cheaper: it needs no second compile, link or executor program per GL program, and costs one 16-byte upload when the draw target's orientation or height changes.
      - It takes one uniform vector in each stage that declares it, so the driver reports `GL_MAX_VERTEX_UNIFORM_VECTORS` 254 and `GL_MAX_FRAGMENT_UNIFORM_VECTORS` 222, still above ES 2.0's minimums (128 and 16).
    - **Viewport and scissor.** y becomes `H - (y + h)`.
    - **Culling and `gl_FrontFacing`.** The driver sends WebGL the opposite `frontFace` (CW for CCW). Negating y reverses every primitive's winding, so inverting the front-face mode keeps both culling and `gl_FrontFacing` as GL defines them (§3.5.1). The shader needs no change.
    - **`gl_FragCoord.y`** is emitted as `_gFlip.y + _gFlip.x * gl_FragCoord.y`, which is `H - y` when flipped. A pixel center k + 0.5 maps to (H - k - 1) + 0.5, so centers stay at half-integers.
    - **`dFdy`.** `GL_OES_standard_derivatives` is exposed (F4), so `dFdy(e)` is emitted as `_gFlip.x * dFdy(e)`. `fwidth` sums absolute values and needs no change.
    - **`gl_PointCoord`.** ES 2.0.25 §3.3 puts t's origin at the point's upper left in window space, so flipping window y reverses t. It is emitted as `vec2(gl_PointCoord.x, 0.5 + _gFlip.x * (gl_PointCoord.y - 0.5))`.
    - **Polygon offset** is unaffected: §3.5.5's offset uses the slope magnitudes |∂z/∂x| and |∂z/∂y|, and a y flip changes only the sign of ∂z/∂y.
    - **Readbacks and copies.** `glReadPixels`, `glCopyTexImage2D` and `glCopyTexSubImage2D` from a window surface read the rectangle at `H - (y + h)`.
      - Reads always stage, and the driver reverses rows as it packs them.
      - Copies carry `COPY_FLIP_Y`, and the executor copies with reversed rows: a `blitFramebuffer` with reversed destination y for RGB and RGBA images, or reversed rows in its read-convert path for the others.
    - **Rasterization ties.** WebGL's tie rule for pixel centers on an edge is mirrored in y. ES 2.0 leaves that rule to the implementation, only asking that shared edges produce no gaps or double hits, which still holds.
  - **EGLImage siblings are not flipped, on render or on sample** (a deliberate deviation from the 2026-11-30 instruction's "or another BO-backed target"; Open decision 8).
    - A sibling samples top row first, as on Linux: a dma-buf imported as a texture has storage row 0 at t = 0.
    - Rendering into a framebuffer object with a sibling attached is also unflipped, as in Mesa, which flips only window framebuffers. ES 2.0.25 §4.4.3 makes rendering to an attached image and sampling it an identity: window (x, y) of the framebuffer object is texel (x, y). Flipping sibling targets while sampling them unflipped would break that within one context.
    - It would also turn wlroots' output upside down. wlroots already flips its own projection when it renders into a dma-buf, for exactly this storage order.
    - Uploads into a sibling (`glTexSubImage2D`) write GL row 0 to storage row 0, unflipped.
  - **GEM handles (review I4).** The driver keeps its own DRM open file: `open("/dev/dri/renderD128")` on every platform. All its imports live there, in a refcounted handle table (`drm::Handles`). The EGLImage and each of its siblings hold a reference, and `GEM_CLOSE` happens only when the last reference drops. A PRIME reimport that returns an existing handle adds a reference.
    - The handles of window frames from libgbm (or libwayland-egl's GBM device) belong to that library's open file.
    - The driver lists them through its alias from `_wpk_gbm_device_acquire_fd`, which shares that file's handle namespace. It never imports or closes a handle there.
- **G10. CPU-tier dma-buf EGLImages are `EGL_BAD_MATCH`.** The driver writes one diagnostic naming the boundary. No target program's GL path needs them: Wayland GL clients hand GPU-tier fronts, and `foot` uses `wl_shm`. Slice 7 adds them if bring-up needs them (Open decision 5).
- **G11. Swap.**
  - **Throttling.** Every window `eglSwapBuffers` first waits for the seqno of the swap two before it (a real GPU wait), so at most two frames are in flight.
  - **No copy.** `eglSwapBuffers` submits the frame's commands and hands the frame's BO over through the finish hook (G9). It copies nothing.
  - **Buffer contents after a swap are destroyed.** `EGL_SWAP_BEHAVIOR` is `EGL_BUFFER_DESTROYED`, as on Mesa: each frame renders into a different BO. `EGL_BUFFER_PRESERVED` is not supported.
    - Window-capable configs on GBM and Wayland displays lack `EGL_SWAP_BEHAVIOR_PRESERVED_BIT`.
    - `eglSurfaceAttrib(EGL_SWAP_BEHAVIOR, EGL_BUFFER_PRESERVED)` on any surface of those configs is `EGL_BAD_MATCH` (EGL 1.5 §3.5.6).
    - The surfaceless display's three configs keep the bit, since a pbuffer swap changes nothing.
  - **GBM** ignores the swap interval, as Mesa does: the program throttles with page flips. A swap with no free GBM slot fails with `EGL_BAD_ALLOC`.
  - **Wayland** with interval 1 (the default) requests `wl_surface.frame` at each present and waits on a private queue for the previous frame's callback. Interval 0 does not wait.
  - `EGL_MIN_SWAP_INTERVAL` is 0 and `EGL_MAX_SWAP_INTERVAL` is 1.
- **G12. Native hooks.** The driver calls the existing private hooks of `libc/glue/gbm_window.h` and `libc/glue/wayland-native.h`, and the `wl_proxy_*` and `wl_display_*` client calls swap interval needs, through Rust `#[linkage = "extern_weak"]` declarations.
  - A program that links neither library therefore links unchanged.
  - The driver defines the weak EGL hooks `libwayland-egl` calls: `_wpk_egl_window_retarget` and `_wpk_egl_request_native_drain`.
  - `libgbm`, `libwayland-egl` and `libdrm` do not change. If rustc or wasm-ld refuses a weak function import, stop and report; do not add a C shim or `--allow-undefined`.
  - Task 0 decides whether this works, before any task depends on it (review I6).
  - **Native layouts (review M5).** `wpk_gbm_frame` (fd, handle, width, height, format, pitch, two owner pointers) and `wpk_wlegl_frame` (fd, handle, width, height, two owner pointers) differ. Each gets its own `#[repr(C)]` mirror with size and offset asserts.
    - The contracts of `_wpk_gbm_device_metadata` and `_wpk_gbm_surface_metadata` are their definitions in `libc/glue/libgbm_stub.c` (lines 158 and 275), not declarations in `gbm_window.h`.
    - A `wpk_gbm_window_retirement` capsule passed to `_wpk_gbm_window_release_pending` must stay globally reachable until both of its fields clear, as `gbm_window.h` requires. The driver keeps these in a process-global static list.
  - **CPU-front GBM surfaces are refused (review I8).** `_wpk_gbm_window_prepare` allocates a CPU-tier front when the surface's flags include `GBM_BO_USE_WRITE`, `GBM_BO_USE_LINEAR` or `GBM_BO_USE_CURSOR` (`libgbm_stub.c:1426–1427`), and the driver renders into the front directly, which needs a kgpu BO. So `eglCreateWindowSurface` reads the flags (`_wpk_gbm_surface_metadata`) and refuses such a surface with `EGL_BAD_MATCH` and one diagnostic: `kandelo-gl: GBM surface flags 0x<f> need a CPU front, which kgpu windows do not support`.
- **G13. Node.**
  - With `kgpuDisplay`, the GPU worker starts for display even without a renderer, and the executor's presenter runs over the null backend, which draws nothing.
  - `VblankClock` falls back to its timer.
  - Context creation still answers `-19` without an embedder WebGL 2 factory.

## Global constraints

- **Clean room.** Never open `host/src/webgl/**`, `libc/glue/libglesv2_stub.c`, `libc/glue/libegl_stub.c` or `libc/glue/gl_abi.h`. `libc/glue/libwayland-egl.c` includes `gl_abi.h`; don't follow that include. Don't read the architecture doc's description of the old stack's internals either.
  - Permitted: the Khronos and WebGL specifications above; `libc/glue/libgbm_stub.c`, `libwayland-egl.c`, `gbm_window.h` and `wayland-native.h` as the hook contracts; and the kernel DRM, KMS, fence and BO code.
  - Also permitted, for semantics to match bit for bit: `host/src/dri/{vblank-clock,kms-gamma,scanout-format,cursor-plane}.ts`.
- **The old stack is untouched.** `host/src/webgl`, the `host_gl_*` imports, the C GL/EGL libraries, `libgbm`, `libwayland-egl` and the kernel worker's KMS presenters are unchanged. Only machines of ruling G1 take the new path.
- **Never wait unless the GPU must answer.** These may wait: `glFinish`, `glReadPixels`, `glReadnPixelsEXT`, a buffer read-back, `eglClientWaitSync`, the swap throttle (G11), the Wayland frame-callback wait, and a free-front wait.
  - These answer from the model, with no kgpu call: `glGetGraphicsResetStatusEXT`, `eglGetSyncAttrib` on a sync already seen signaled, and every query. The model learns of a loss at the next kgpu call the driver already makes (a submit, wait or flush poll).
- **Rust decides.** These policies live in Rust (kernel or executor): retirement, error-check placement, restart, presenter composition, the choice of scanout-conversion shader, gamma and cursor composition, and which BOs a stream may touch. TypeScript performs WebGL, canvas, ImageBitmap, `requestAnimationFrame` and copy effects only.
- **No hidden round trips.** A native test counts kgpu calls for every new modeled answer.

## Review focus

1. **Another context's call, or another context's data, between a refused call and its check (F14).**
   - The run check must come before each of these: the presenter's own draws at a vblank, device work, the executor's internal work for a context (seeds, blits, converted copies), and the next record's context.
   - A refused bind must not let the same run read another context's object: context switches bind null.
   - A faulted run's readbacks must never be posted.
   - Whatever it wrote into a listed BO (a window frame or a sibling) must be zero before another context, the presenter or a readback can see it.
   - A refusal must fault only the context whose run made it, never the presenter, the device or the next context.
   - Pinned in Task 3: `presenter_runs_after_check`, `refusal_reported_to_its_context_only`, `refused_bind_leaks_nothing` (WebGL double), `readbacks_dropped_on_failed_check` and `device_run_failure_faults_device`.
   - Pinned in Task 7 (`faulted_run_bo_writes_zeroed`) and Task 8b.
2. **A program that never releases buffers.**
   - A GBM program that never calls `gbm_surface_release_buffer`, and a Wayland compositor that never sends `wl_buffer.release`, must block or fail only that program's frame.
     - On GBM, commands that need the window's color buffer are skipped and the swap is `EGL_BAD_ALLOC`.
     - On Wayland, the frame's first color-buffer command blocks in a dispatch of the private queue.
   - The GPU worker, the kernel and other processes must never stall.
   - Pinned in Task 9 (`swap_without_free_slot_bad_alloc`) and Task 10 (`unreleased_fronts_block_only_client`).
3. **A reset while a flip is pending or a BO is scanned out.**
   - Pending commits must still complete, from timer vblanks while the device is down.
   - After restart the scanout shows the BO's zeroed contents until it is redrawn, with no fault and no stale image.
   - A program waiting for a flip event must never hang.
   - Pinned in Task 8a (`flip_completes_while_device_down`, `restart_replays_display_state`).
4. **Hidden page or a slow sink.**
   - With `requestAnimationFrame` stopped in a hidden tab, vblanks stay at 60 Hz (`VblankClock`'s timer).
   - Frames do not queue: at most one is unacknowledged, and later ones are skipped, not buffered.
   - Pinned in Task 8b (`sink_backpressure_skips_frames`, `hidden_page_keeps_vblank_rate`).
5. **A BO freed while in use.**
   - A process may exit, `GEM_CLOSE` or `RMFB` while its BO is in flight, scanned out or pending in a flip.
   - The kernel keeps the BO until its last in-flight submission retires and until a display record that stops scanning it out has been applied.
   - `BoDestroy` always follows its last use in the ring.
   - Pinned in Task 6 (`bo_held_until_submission_retires`) and Task 8a (`scanout_holds_bo_until_replacement_applied`).

---

### Task 0: Prove weak native hooks link from the Rust archive (G12, review I6)

A short experiment, before anything depends on it. On wasm, a `#[linkage = "extern_weak"]` static may lower to a data symbol, which fails against libgbm's function definitions with a symbol type mismatch. Tasks 9–11 depend on the answer.

**Files:**
- Create: `.scratch/kgpu-weak-probe-<run>/` (disposable): a probe staticlib crate, `hook_def.c` (defines `int _wpk_probe_hook(int)`) and `main.c`, which calls the probe's Rust function. That function calls the hook if it is non-null and prints `called` or `absent`.
- Record: the findings in the slice ledger (`.superpowers/sdd/2026-11-29-rust-gpu-slice5-plan/progress.md`), and later in Task 9's commit body.

- [ ] **Step 1: Build the probe** with the real target spec and flags of `crates/kandelo-gl/build-archive.sh`: `--target sdk/rust/wasm32-unknown-kandelo.json`, `-Z build-std=core,alloc,compiler_builtins`, `panic=abort` and LTO. It declares:

```rust
#![feature(linkage)]
extern "C" { #[linkage = "extern_weak"] static _wpk_probe_hook: Option<unsafe extern "C" fn(i32) -> i32>; }
```

- [ ] **Step 2: Link it twice** through the SDK (`scripts/dev-shell.sh sdk/bin/wasm32posix-cc …`): once with `hook_def.c`, once without.
- [ ] **Step 3: Inspect** both with `wasm-objdump -x` and run both on Node (`runCentralizedProgram`). Pass means all of these:
  - no symbol-type-mismatch error from wasm-ld;
  - no `env._wpk_probe_hook` import and no `GOT.func` import;
  - the defined build prints `called`, and the undefined build prints `absent`.
- [ ] **Step 4: On failure, stop and report** with the wasm-ld output and both objdumps. Do not substitute a C shim or `--allow-undefined` (G12). The controller then decides with the maintainer before Task 7.
- [ ] **Step 5: No commit** (the probe is scratch). Append the result line to the ledger.

## Part 5a: completion, error checks, readbacks, loss

### Task 1: Retire on GPU completion (protocol v2)

**Files:**
- Modify:
  - `crates/shared/src/kgpu.rs` (protocol v2 records);
  - `crates/shared/src/lib.rs` (`HOST_ADAPTER_VERSION` 43, history line);
  - `crates/runtime-core/src/dri/kgpu/{mod.rs,queue.rs}`;
  - `crates/gpu-executor/src/{lib.rs,backend.rs,wasm.rs,tests.rs}`;
  - `host/src/kgpu/{gpu-worker.ts,kgpu-host.ts,backend.ts,null-backend.ts,webgl2-backend.ts,records.ts,protocol.ts}`;
  - the WebGL 2 test double under `host/test/support/`;
  - `tools/xtask/src/dump_abi.rs`, with regenerated `host/src/generated/abi.ts` and `abi/snapshot.json`.
- Test: `crates/gpu-executor/src/tests.rs`, `crates/runtime-core` kgpu tests, `host/test/kgpu-host.test.ts`, `host/test/kgpu-ring.test.ts`.

**Interfaces:**
- **Produces, in `wasm_posix_shared::kgpu`.** These are all of protocol v2. Later tasks implement the kinds they own.
  - `KGPU_PROTOCOL_VERSION = 2`.
  - `SUBMISSION_HEADER_SIZE = 32`. `SubmissionHeaderWire { kind, context, seqno: u64, stream_extent_count, buffer_count, payload_len, pad }`. An inline payload of `payload_len` bytes, 4-byte aligned, follows the buffers.
  - `BUFFER_HEADER_SIZE = 16`. `BufferHeaderWire { access, extent_count, bo, pad }`.
    - `KGPU_ACCESS_BO = 4` marks a kgpu BO entry: `extent_count` 0, and `bo` the kernel `BoId`.
    - A CPU BO entry has READ/WRITE extents and `bo` set.
    - A memory entry has `bo` 0.
  - `COMPLETION_SIZE = 32`. `CompletionWire { kind, context, seqno: u64, status: i32, aux: u32, time_us: u64 }`.
  - `SubmissionKind { Submit = 1, ContextCreate = 2, ContextDestroy = 3, BoCreate = 4, BoDestroy = 5, Display = 6 }`.
  - `CompletionKind { Retired = 1, ContextLost = 2, ContextReady = 3, Vblank = 4 }`.
  - Codec functions keep their names; `encode_submission` takes `payload: &[u8]`.
- **Produces, as executor exports** (`wasm.rs`):
  - `ge_version() -> u32`, which answers 2.
  - `ge_handle(record, len, stream, slen, out) -> u32`. It returns 0 for a submit (retirement is deferred) or `COMPLETION_SIZE`.
  - `ge_flush()`.
  - `ge_poll(out: *mut u8, cap: u32) -> u32`, the bytes of completions written.
- **Produces, in the `Backend` trait:**

```rust
/// A fence after every command issued so far; Err is a negative errno.
fn fence_insert(&mut self) -> Result<u32, i32>;
/// 1 signaled, 0 pending, negative errno if the renderer was lost.
fn fence_status(&mut self, fence: u32) -> i32;
fn fence_delete(&mut self, fence: u32);
```

  - The recording backend scripts fence latency: `RecordingBackend::hold_fences(bool)`.
  - The null backend signals at once.
  - The WebGL 2 backend uses `fenceSync(SYNC_GPU_COMMANDS_COMPLETE, 0)` and `getSyncParameter(SYNC_STATUS)`.
- **Executor rule (G3).** `Executor::flush()` makes one fence covering the submits run since the last fence. A batch whose last executed command is a synchronous readback (G3) gets no fence: `flush()` queues its `Retired` records at once. `Executor::poll(out)` answers one `Retired` per context per signaled batch, with the batch's highest seqno for that context, oldest batch first.
  - Fence calls run as a device run (G4) once Task 3 lands.
  - A context that faulted after a submit ran gets no `Retired` for it: its `ContextLost` covers it.
  - A context destroyed with a pending batch still gets its `Retired`, which the kernel needs to unpin.
  - A lost renderer (`fence_status < 0`) faults every live context with `EIO`.
- **Kernel.** `KgpuDevice::complete` accepts `Retired` for any drained submit, as now, and refuses an unknown kind as a malformed batch. Waits are unchanged, so `glFinish` (flush, then wait) now waits for completion.
- **Shell.** `GpuShell` calls `ge_flush` at the end of each `#run`. It calls `ge_poll` after each run and on a `setTimeout(…, 1)` chain while the executor has pending batches (`ge_pending() -> u32`, an export added here). It pushes the polled completions like the others.
  - **Reentrancy (review M4).** Every `ge_poll` call, including the timer chain's, runs inside the shell's `#pumping` guard, through one `#enter(fn)` helper that `pump()` also uses. So a renderer loss raised inside a fence call is reported only after the executor has returned, as `pump()` does today (`gpu-worker.ts` `rendererLost`).
- **Version.** `HOST_ADAPTER_VERSION` goes to 43: the completion and submission wire is kernel-host surface.

- [ ] **Step 1: Write the failing tests.**
  - Executor, with the recording backend holding fences:
    - `submit_answers_no_completion_until_fence_signals`: `handle_record` returns no completion, `poll` returns nothing while held, and one `Retired` (context 1, seqno 3) once released.
    - `one_fence_per_flush_batch`: three submits and one flush make one `fence_insert`.
    - `batches_retire_in_order_across_contexts`
    - `fault_after_run_suppresses_retired`
    - `destroy_with_pending_batch_still_retires`
    - `lost_renderer_faults_live_contexts_eio`
    - `control_records_answer_immediately`
    - `readback_batch_retires_without_fence`: a submit ending in `ReadPixels` makes no `fence_insert` and gets its `Retired` from that pump's `flush`.
    - `draw_after_readback_still_fences`: a batch with a draw after its last read is fenced.
  - Shell (vitest, double): `renderer_loss_in_poll_reported_after_return` (M4).
  - Kernel:
    - `completion_v2_round_trips`
    - `unknown_completion_kind_faults_device`
    - `retire_after_destroy_unpins` (pins counted with `device_pinned_frames`)
  - Node (`kgpu-host.test.ts`), with the double holding fences through a test hook:
    - `glfinish_waits_for_gpu_completion`: `kgpu-egl-clear`'s `glFinish` does not return until the double signals, measured by a 200 ms hold.
    - Every existing `kgpu-host` and `kgpu-ring` case passes over protocol v2.
- [ ] **Step 2: Run them and confirm they fail.**
  - `scripts/dev-shell.sh cargo test -p wasm-posix-shared -p kandelo-gpu-executor -p runtime-core --target aarch64-apple-darwin kgpu`
  - `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-host.test.ts'`
- [ ] **Step 3: Implement.** Rebuild the executor (`scripts/dev-shell.sh bash crates/gpu-executor/build-wasm.sh`) and the kernel (`./run.sh build kernel`). Regenerate the ABI: `scripts/dev-shell.sh bash scripts/check-abi-version.sh update`.
- [ ] **Step 4: Run** the tests above. Expect PASS.
  - Also run `scripts/dev-shell.sh bash scripts/check-abi-version.sh`, which must pass with the program digest unchanged.
  - Then `kgpu-clear`, `kgpu-egl-clear` and `kgpu-egl-triangle` on Firefox, WebKit and Chromium, one run at a time.
- [ ] **Step 5: Run the F13 evidence through agent-job, one engine at a time.** Rebuild `graphics-cts-kgpu` first.
  - `KANDELO_CTS_CHUNKS='performance.blend#000,performance.texture#000' scripts/dev-shell.sh bash scripts/run-graphics-cts.sh gles2 chromium performance --stack kgpu`.
  - Expect: no "WebGL context lost" in the run's diagnostics or result files, and every case Pass. Expect `performance.blend` fill rates below 1 TPix/s, against the 43 TPix/s that recorded the old backlog. Record each chunk's wall time: honest calibration makes the chunks shorter.
  - `KANDELO_CTS_CHUNKS='performance.texture#000,stress.draw#000' … gles2 webkit all --stack kgpu`, in one browser. Expect `stress.draw` 22/22.
  - Record both in `docs/graphics/kgpu-conformance.md` under a "Slice 5 Task 1" heading, with build ids.
- [ ] **Step 6: Measure fence-signal latency (review I2).**
  - Add a test to `kgpu-crossing-bench.spec.ts` (tagged `@slow`): `fence latency`. A GPU worker with `requestAnimationFrame` removed submits a 4x4 clear 200 times, waiting for each `Retired` in turn.
  - Record the median and 95th percentile of the time from `ge_flush` to the `Retired` push, per engine, on Firefox, WebKit and Chromium.
  - Record also the same for a clear followed by `ReadPixels`, which retires at once.
  - Write them to `docs/measurements/2026-11-30-kgpu-fence-latency.md`. Expect the readback case to show no task hop. The plain case is whatever it is; record it, since `glFinish`'s cost now includes it.
- [ ] **Step 7: Commit** `GPU: Retire kgpu work when the GPU completes it`. The body names F13 and the protocol and host-adapter bumps.

### Task 2: Readbacks through the kernel worker (G5, R21/R22)

**Files:**
- Modify: `host/src/kgpu/{gpu-worker.ts,kgpu-host.ts,records.ts,protocol.ts}`, `crates/gpu-executor/src/{backend.rs,wasm.rs,lib.rs}`, the test double.
- Modify docs:
  - `docs/architecture.md`: the GPU worker section, and the Known gaps "Termination in browsers" entry, which is removed and recorded as closed;
  - `docs/program-extensions.md`: the reset bullet.
- Test: `host/test/kgpu-host-lifecycle.test.ts`, `host/test/kgpu-host.test.ts`.

**Interfaces:**
- **The backend writes into a target, not into extents.** `Backend::read_pixels` and `read_buffer` take `dst: ReadTarget` instead of extents:

```rust
pub struct ReadTarget { pub seqno: u64, pub buffer: u32, pub offset: u32, pub len: u32 }
```

  The executor has checked `len` against the WRITE entry, as now.
- **The shell posts readbacks.** (Task 3 makes them wait for their run's check.) The `read_pixels` and `read_buffer` imports gather into a fresh `ArrayBuffer` and post it on the session port as `{type: "readback", context, seqno, buffer, offset, bytes}` with `[bytes]` transferred. Each posted message increments `#readbacks`. Every completion the shell pushes carries `aux = #readbacks` (mod 2^32), counted before the push.
- **The kernel worker writes them.** `KgpuHost` keeps, per forwarded submit with a WRITE entry, `(context, seqno) -> extents per buffer`, parsed from the drained record (`records.ts`, `writeExtents(record)`).
  - On each readback it checks `offset + bytes.length` against that buffer's total, and writes across the extents.
  - It holds completions until it has received `aux` readbacks, then delivers them in order.
  - A readback for an unknown (context, seqno), or past its buffer, fails the session as a protocol fault.
- **Failure closes the session.** On fail, `KgpuHost` closes the session port before calling `terminate()`, so a worker that outlives `terminate()` reaches no listener.

- [ ] **Step 1: Write the failing tests.**
  - `readback_lands_before_retirement`: a `glReadPixels` result is in guest memory when its wait returns.
  - `completion_waits_for_its_readbacks`: the double delays the port message after the ring completion, and the kernel sees the `Retired` only after the bytes landed.
  - `zombie_worker_cannot_write_after_reset`:
    - A test `WorkerHandle` whose `terminate()` resolves while its fake shell keeps running.
    - After the reset, the fake posts a readback and pushes a completion.
    - The group bytes are unchanged, the kernel gets no completion, and `device_pinned_frames` is 0.
  - `readback_past_buffer_faults_session`
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the vitest files above and the executor tests (PASS). Then `kgpu-egl-clear` and `kgpu-egl-fbo` (in `host/test/kgpu-host.test.ts`), and `kgpu-egl-clear.spec.ts` on three engines, whose 20-run pin invariant must hold.
- [ ] **Step 5: Commit** `GPU: Keep the GPU worker from writing guest memory`.

### Task 3: One error drain per context run (F14, G4)

**Files:**
- Modify: `crates/gpu-executor/src/{lib.rs,backend.rs,tests.rs}`, `host/src/kgpu/{webgl2-backend.ts,backend.ts,gpu-worker.ts,protocol.ts}`, the test double.
- Create: `docs/measurements/2026-11-30-kgpu-run-check.md`.
- Modify docs: `docs/architecture.md`, the Known gaps "Error attribution and its cost" entry.
- Test: executor tests, `host/test/kgpu-host.test.ts`, `apps/browser-demos/test/kgpu-crossing-bench.spec.ts`.

**Interfaces:**
- **Produces:** `fn check(&mut self) -> i32;` in `Backend`. It returns 0, `-ENOMEM` for `OUT_OF_MEMORY`, `-EPROTO` for any other error, or `-EIO` if the renderer is lost. It drains at most 16 flags; a 17th is `-EPROTO`.
- **Executor.** It tracks `run: Option<Run>`, where `enum RunOwner { Context(u32), Device }` and `struct Run { owner: RunOwner, first_seqno, last_seqno, first_command, last_command }`.
  - Task 7 adds `wrote_bos: Vec<u32>` to `Run`, for G4's zero-on-fault. BOs do not exist in this task, so there is nothing to zero yet; this task neither checks before BO writes nor clears anything.
  - **When it checks.** It calls `check()` before handling a record of another owner, before `flush()` returns, before and after every device run, and after the branch-on-result calls of G4.
  - **A device run** brackets `bo_create`, the presenter's uploads and `present` (Task 8b), and `fence_insert`, `fence_status` and `fence_delete`. Its failure makes `ge_handle`, `ge_flush` or `ge_poll` return `GE_DEVICE_FAULT` (`u32::MAX`), and the shell then reports the worker failed (device reset, G6).
  - **A context fault** faults `run.owner`'s context with the mapped errno. Its `diag` line is `kgpu: context <c> refused a call in seqno <a>..<b>, commands <i>..<j>: <errno>`, written through the backend's console import.
- **Backend.**
  - `check()` returns the result above. After any nonzero result it has also cleared `held`, its record of GL's bindings (`webgl2-backend.ts`), so the next call rebinds from scratch.
  - **Null bindings at a context switch (G4, C1).** When the backend starts a different kgpu context's work, it binds null at each binding point the previous context had set (through `held`), so nothing of the previous context stays bound.
  - Every method that today returns `status()` returns 0 without `getError`, except those G4 keeps.
  - `checkEachCall: boolean` in `GpuWorkerInit` makes the backend call `check()` itself after each call and remember the first failure for the executor's next `check()`.
- **Shell.** Readback payloads (Task 2) are staged in `#staged: ReadbackMessage[]`. They are posted when the executor reports the run's check passed: the new import `run_checked(ok: u32)`, called by the executor after each context check. A failed check drops them, and `aux` counts posted messages only.
- **Bench.** `kgpu-crossing-bench.spec.ts` gains the variant "per-run check", with one `check()` per submit. It also gains a context-switch variant that alternates two contexts' draws, which measures the null bindings.

- [ ] **Step 1: Write the failing tests** (executor with the recording backend scripting errors; double for Node):
  - `refusal_reported_to_its_context_only`: context A's draw is refused, then context B's draw runs in the same pump. A is lost with `EPROTO`, B retires, and B's later reads are correct.
  - `multiple_error_flags_drained`: two scripted flags give one `check` and no flag left for the next run.
  - `out_of_memory_maps_to_enomem`
  - `same_context_runs_share_one_check`: five submits of one context cost one `check` call.
  - `presenter_runs_after_check`: a scripted presenter call is preceded by `check` (stubbed until Task 8b, then live).
  - `check_each_call_same_outcome`: the same scripted refusal faults the same context in both modes, and only the diagnostic's command range narrows.
  - `device_run_failure_faults_device`: a scripted error inside `fence_insert`, and one inside `bo_create`, each make the call return `GE_DEVICE_FAULT`, and no context is charged.
  - `context_switch_binds_null`: after context A's draw, context B's first call finds every binding point A used set to null in the double.
  - `readbacks_dropped_on_failed_check`: a run with a `ReadPixels` and then a scripted refusal posts no readback message, and `aux` does not advance.
  - `refused_bind_leaks_nothing` (C1). Node, over the WebGL 2 double, which gains `refuseNext(callName)` and keeps GL's real bindings apart from the backend's `held` cache.
    - Context A uploads a texture of 0xA5 bytes and draws with it.
    - Context B's `bindTexture` is refused. Then, in the same run, B draws sampling unit 0 into its pbuffer and reads it back into guest memory.
    - Unit 0 holds null, not A's texture (null bindings at the switch), and no 0xA5 byte reaches B's guest buffer: the readback is dropped.
    - Task 7 extends this test with a draw into a listed sibling BO, which must read zero after the fault (`faulted_run_bo_writes_zeroed`).
    - B is lost with `EPROTO`, and A's next draw and read are correct.
    - After the fault, the double shows that the backend rebinds everything (`held` was cleared).
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the executor and Node tests (PASS). Then `kgpu-egl-triangle.spec.ts` on three engines.
- [ ] **Step 5: Measure.**
  - Run `kgpu-crossing-bench.spec.ts` before (the Task 2 commit) and after, on Firefox, WebKit and Chromium, one engine at a time, through agent-job. Use the same method as the 2026-11-29 note: 20 repetitions after 3 warm-ups, with the machine load recorded.
  - Write `docs/measurements/2026-11-30-kgpu-run-check.md` with per-draw medians and spread for both variants. A claim needs a win beyond run-to-run spread; if any engine does not show one, say so.
- [ ] **Step 6: Commit** `GPU: Check WebGL errors once per context run`.

### Task 4: Loss, status, restart and `kandelo.kgpu.v2` (G6, G7)

**Files:**
- Modify:
  - `crates/shared/src/kgpu.rs` (v2 structs and ops), `crates/shared/src/lib.rs` (request 603 and its descriptor);
  - `crates/program-abi/src/program_extensions.rs` (`kgpu_v2`);
  - `crates/runtime-core/src/dri/kgpu/{mod.rs,context.rs}` and `crates/kernel/src/wasm_api.rs`;
  - `host/src/kgpu/kgpu-host.ts`, the process worker's extension dispatch (beside `KGPU_V1`), `host/src/browser-kernel-host.ts`, `host/src/node-kernel-host.ts`;
  - `crates/kandelo-gl/src/{kgpu.rs,egl/context.rs,egl/display.rs,gles/entry.rs,gles/state.rs}`;
  - `tools/xtask` (program extensions and the `kgpu_v2.h` header in `crates/kgpu-stream/include`);
  - docs: `docs/program-extensions.md` (new "GPU command submission version 2" section) and `docs/abi-versioning.md`.
- Create: `apps/browser-demos/test/kgpu-reset.spec.ts`, `programs/kgpu-egl-robust.c`.
- Test: kernel tests, `crates/kandelo-gl` tests, `host/test/kgpu-host-lifecycle.test.ts`.

**Interfaces:**
- **Produces, as `kandelo.kgpu.v2.__kandelo_kgpu_v2(arg, size, op) -> i32`,** with v1's errors and blocking rules. The process worker serves it with kernel-host request `extension_requests::KGPU_V2 = 603` and an InOut descriptor sized by `size`.

| op | name | struct | bytes |
|---|---|---|---|
| 1 | `KGPU2_OP_CONTEXT_CREATE` | `KgpuContextCreate` (v1's) | 8 |
| 2 | `KGPU2_OP_CONTEXT_DESTROY` | `KgpuContextDestroy` (v1's) | 8 |
| 3 | `KGPU2_OP_SUBMIT` | `KgpuSubmit` (v1 layout; `buffers_addr` names `KgpuBufferV2` entries) | 40 |
| 4 | `KGPU2_OP_WAIT` | `KgpuWait` (v1's) | 24 |
| 5 | `KGPU2_OP_CONTEXT_STATUS` | `KgpuContextStatus { context: u32, flags: u32, status: i32 /*out: 0 or -errno*/, reset: u32 /*out*/ }` | 16 |
| 6 | `KGPU2_OP_FENCE_EXPORT` | `KgpuFenceExport { context: u32, flags: u32, seqno: u64, fd: i32 /*out*/, pad: u32 }` | 24 |

  - `KgpuBufferV2 { addr: u64, len: u32, access: u32, fd: i32, handle: u32 }` is 24 bytes.
    - A memory entry has `fd` -1 and `handle` 0.
    - A BO entry has `access & KGPU_ACCESS_BO`, `addr` 0 and `len` 0. Its `fd` is a DRM fd with `handle` its GEM handle, or a PRIME fd with `handle` 0.
    - Until Task 6, a BO entry answers `-95`.
  - Op 6 answers `-95` until Task 5.
  - Reset classes: `KGPU_RESET_NONE = 0`, `GUILTY = 1`, `INNOCENT = 2`, `UNKNOWN = 3`.
- **Kernel status.** `Context` gains `lost_status: i32` and `reset: u32`.
  - `ContextLost` with `-EIO` sets UNKNOWN. With any other errno it sets GUILTY.
  - `reset()` sets `-EIO` and UNKNOWN on every context.
  - A context destroyed or never created answers `-ENOENT`.
- **Restart, decided in the kernel.** `kernel_kgpu_reset() -> i32` returns the restart delay (100) or -1, by `RESTART_LIMIT = 3` resets per `RESTART_WINDOW_NS = 60_000_000_000` of host monotonic time.
  - `KgpuHost` restarts after the delay, then calls `setRenderer(true)`.
  - The kernel then queues `restart_replay()`. Here it covers contexts only; Task 6 adds BOs and Task 8a display state.
  - The timer-mode vblanks while the device is down (G6) come with display machines, in Task 8a.
- **Embedder.** `BrowserKernel.restartGpu(): Promise<void>` and `NodeKernelHost.restartGpu()`, over the kernel worker's `restartKgpu()`.
- **Driver.** `Device` gains:

```rust
fn status(&mut self, context: u32) -> Result<(i32 /*errno*/, u32 /*reset*/), i32>;
fn fence_export(&mut self, context: u32, seqno: u64) -> Result<i32, i32>;
```

  - The driver now uses v2 for every op.
  - On `-EIO` it calls `status` once, then writes `kandelo-gl: <call>: GPU context lost: <errno name> (<meaning>)`. The meanings: `EPROTO` driver defect, `ENOMEM` out of GPU memory, `ENOTSUP` renderer below limits, `EIO` renderer lost or device reset, `EACCES` unlisted BO (driver defect).
  - `GL_EXT_robustness` joins `GL_EXTENSIONS`, with `glGetGraphicsResetStatusEXT`, `glReadnPixelsEXT`, `glGetnUniformfvEXT` and `glGetnUniformivEXT`. `GL_RESET_NOTIFICATION_STRATEGY_EXT` and `GL_CONTEXT_ROBUST_ACCESS_EXT` are queryable.
  - A reset is reported once (GUILTY or UNKNOWN), then `GL_NO_ERROR`. The status call makes no kgpu call.
  - `EGL_EXT_create_context_robustness` joins the display extensions.
    - `EGL_CONTEXT_OPENGL_ROBUST_ACCESS_EXT` true is accepted: WebGL 2 guarantees robust buffer access.
    - `EGL_CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY_EXT` takes `NO_RESET_NOTIFICATION_EXT` (the default) or `LOSE_CONTEXT_ON_RESET_EXT`.
    - Any other value is `EGL_BAD_ATTRIBUTE`.
  - With `NO_RESET_NOTIFICATION_EXT`, `glGetGraphicsResetStatusEXT` always answers `GL_NO_ERROR` (EXT_robustness), though the context is still lost.

- [ ] **Step 1: Write the failing tests.**
  - Kernel:
    - `context_status_reports_executor_errno` (EPROTO, GUILTY)
    - `reset_status_unknown_after_device_reset`
    - `restart_policy_backs_off_after_three_resets` (fourth within 60 s answers -1; after 60 s, 100)
    - `v2_bo_entry_and_fence_export_answer_eopnotsupp_until_implemented`
    - `v1_and_v2_both_served` (a v1 program and a v2 program run on one machine; each gets its own version's op set and sizes, and v1's ops 5 and 6 stay `-22`)
  - Driver:
    - `loss_diagnostic_names_executor_errno`
    - `reset_status_reported_once`
    - `no_reset_notification_answers_no_error`
    - `get_graphics_reset_status_makes_no_kgpu_call`
    - `readn_pixels_bounds_buf_size` (`GL_INVALID_OPERATION` when `bufSize` is short, EXT_robustness)
    - `robust_context_attributes`
  - Node: `worker_crash_restarts_device`. Kill the GPU worker under `kgpu-egl-robust`, which prints the reset status, then exits. A second run of `kgpu-egl-clear` reads 51 102 153 255 after the automatic restart.
  - Link: in `kgpu-gl-link.test.ts`, `v2_import_links_without_allowance`.
    - `libc/glue/kandelo-link-imports.txt` is byte-identical to `HEAD` and holds no `__kandelo_kgpu_v2` line.
    - The linked program imports `kandelo.kgpu.v2.__kandelo_kgpu_v2`.
    - wasm-ld reported no undefined symbol.
  - Browser `kgpu-reset.spec.ts`, three engines:
    - A test hook (`GpuWorkerInit.testHooks.loseContextAfter`, used only by specs) calls `WEBGL_lose_context.loseContext()` after N records.
    - `kgpu-egl-robust` reports `GL_UNKNOWN_CONTEXT_RESET_EXT`.
    - The next run succeeds.
    - `devicePinnedFrames` is 0 after both.
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
  - Declare `kgpu_v2` with `link_allowance: false` (G7, review I5), so `cargo xtask program-extensions` leaves `libc/glue/kandelo-link-imports.txt` unchanged.
  - Regenerate `abi/program-extensions.json` (`cargo xtask program-extensions`), the generated host constants, `kgpu_v2.h` and `abi/snapshot.json`.
  - Check `git status --short libc/glue` is empty before rebuilding. A change there would re-key every package.
  - Rebuild `libkandelo_gl.a`, the executor, the kernel and the programs.
- [ ] **Step 4: Run.**
  - The cargo command of Task 1, plus `-p kandelo-gl -p wasm-posix-program-abi`.
  - `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-host.test.ts test/kgpu-host-lifecycle.test.ts test/kgpu-gl-link.test.ts'`. `kgpu-gl-link` must now list `kandelo.kgpu.v2.__kandelo_kgpu_v2` as the only GPU import.
  - `scripts/dev-shell.sh bash scripts/check-abi-version.sh` (program digest unchanged).
  - `kgpu-reset.spec.ts` on three engines.
- [ ] **Step 5: Docs.** Add the v2 section to `docs/program-extensions.md`, with the table, reset classes, restart policy and status. Update the architecture Known gaps: "Restart is not public" and "Lost-context status" are closed. Record G6 in the GPU worker section.
- [ ] **Step 6: Commit** `GPU: Report kgpu context status and restart the device after a loss`.

## Part 5b: fences

### Task 5: kgpu fences, `sync_file` export and EGL syncs (G8)

**Files:**
- Modify: `crates/runtime-core/src/dri/{fence.rs,kgpu/mod.rs,sync_file.rs}`, `crates/kandelo-gl/src/egl/{mod.rs,entry.rs,sync.rs (new)}`, `crates/kandelo-gl/src/gles/cmdbuf.rs`.
- Modify docs: `docs/architecture.md` "Explicit synchronization": add the kgpu source and state that D-17 does not apply to it.
- Create: `programs/kgpu-egl-fence.c`.
- Test: `crates/runtime-core/src/dri/sync_tests.rs`, `crates/kandelo-gl/src/egl/tests.rs`, `host/test/kgpu-host.test.ts`.

**Interfaces:**
- **Produces:** `fence::Source::Kgpu { context: u32, seqno: u64 }`, on a fence context per kgpu context (`fence::context_alloc()` at create).
  - `KgpuDevice` keeps `fences: BTreeMap<(u32, u64), Fence>` of exported or attached fences.
  - `retire` signals each fence at or below the seqno with 0 and the retirement time.
  - `lose` and `reset` signal the context's pending fences with `-EIO`.
  - The driver name is `"kgpu"` and the timeline `"kgpu-<context>"` (`SYNC_IOC_FILE_INFO`).
- **Produces:** `Fence::ring_ordered_for_kgpu(&self) -> bool`. It is true for a leaf of `Source::Kgpu`, and for an array or chain whose unsignaled leaves are all `Source::Kgpu`.
- **`KGPU2_OP_FENCE_EXPORT`** returns a close-on-exec `sync_file` for `(context, seqno)` of the caller's own context.
  - A retired seqno gives a signaled stub.
  - A seqno never assigned is `-EINVAL`.
  - A lost context gives a fence signaled with `-EIO`.
- **Driver**, in `egl/sync.rs`:
  - **Extensions.** `EGL_KHR_fence_sync`, `EGL_KHR_wait_sync` and `EGL_ANDROID_native_fence_sync` join the display extensions. `eglCreateSync`, `eglDestroySync`, `eglClientWaitSync`, `eglWaitSync` and `eglGetSyncAttrib` (1.5 core) are implemented, with their KHR aliases.
  - **A fence sync** (`EGL_SYNC_FENCE`, or `EGL_SYNC_NATIVE_FENCE_ANDROID` without an fd) flushes the current context and records `(context, seqno)` of that flush, so `glFlush` semantics hold (EGL 1.5 §3.8.1). It is created unsignaled.
  - **Client waits.** `eglClientWaitSync` is `Device::wait` with the timeout. `EGL_SYNC_FLUSH_COMMANDS_BIT` flushes first. `ETIME` answers `EGL_TIMEOUT_EXPIRED`, and success `EGL_CONDITION_SATISFIED`. On `-EIO` the sync becomes signaled and the wait answers `EGL_CONDITION_SATISFIED`, after the driver's loss diagnostic: EGL has no failed-sync state, and the lost work will never run, so a waiter must not hang. The loss itself reaches the program through `EGL_CONTEXT_LOST` and the reset status.
  - **Status.** `eglGetSyncAttrib(EGL_SYNC_STATUS)` polls with a zero timeout, a real but non-blocking device call, and caches a signaled answer.
  - **Native fences.** `eglDupNativeFenceFDANDROID` exports once (`fence_export`) and returns `dup`s. With an fd, the sync owns that `sync_file` (condition `EGL_SYNC_NATIVE_FENCE_SIGNALED_ANDROID`), and its waits `poll()` the fd.
  - **Server waits.** `eglWaitSync` on a kgpu sync returns `EGL_TRUE` at once (G8). On an imported fd it polls the fd to completion on the CPU.
  - **Not exposed:** `EGL_KHR_reusable_sync`.

- [ ] **Step 1: Write the failing tests.**
  - Kernel:
    - `kgpu_fence_pending_until_retired`
    - `kgpu_fence_errors_on_loss_and_reset`
    - `fence_export_sync_file_polls_ready_after_retire`
    - `export_retired_seqno_is_signaled_stub`
    - `merge_kgpu_with_sw_fence_waits_for_both`
    - `ring_ordered_for_kgpu_only_for_kgpu_leaves`
  - Driver (FakeDevice):
    - `fence_sync_flushes_and_records_seqno`
    - `client_wait_timeout_and_satisfied`
    - `dup_native_fence_fd_exports_once`
    - `wait_sync_on_kgpu_fence_makes_no_wait`
    - `get_sync_attrib_signaled_is_cached`
  - Node: `programs/kgpu-egl-fence.c` makes a native fence after a clear, `poll()`s its fd with a 0 timeout while the double holds fences (not ready), then with -1 (ready after release), and prints `fence ok`.
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `runtime-core` (sync and kgpu tests), `kandelo-gl` and the Node test (PASS). Then `kgpu-egl-triangle.spec.ts` on Firefox.
- [ ] **Step 5: Commit** `GPU: Signal kernel fences from kgpu completions`.

## Part 5c: buffers, display, GBM and Wayland

### Task 6: kgpu BOs in the kernel and the executor (G9)

**Files:**
- Modify:
  - `crates/runtime-core/src/dri/{bo.rs,mod.rs,implicit_sync.rs,kgpu/mod.rs,kgpu/queue.rs}`, and the `WPK_CREATE_GPU_BO` and `WPK_CHECK_BO_FORMAT` handlers in `crates/runtime-core/src/syscalls.rs` and `syscalls_owned.rs` (their tests start near `dri_ioctl_create_gpu_bo_returns_handle_stride_and_calls_host`);
  - `crates/kernel/src/wasm_api.rs` (`kernel_kgpu_set_display`);
  - `crates/gpu-executor/src/{lib.rs,backend.rs,tests.rs}`, `host/src/kgpu/{webgl2-backend.ts,backend.ts,gpu-worker.ts,kgpu-host.ts}`, the double;
  - `host/src/browser-kernel-host.ts`, `host/src/node-kernel-host.ts`, `host/src/kernel-worker.ts` (the G1 option and the throws).
- Test: `crates/runtime-core` (new `dri/kgpu/bo_tests.rs`), executor tests, `host/test/kgpu-host.test.ts`.

**Interfaces:**
- **Produces:**
  - `BoTier::Kgpu`, and `BoTier::is_device_only(self) -> bool` (G9).
  - `ProcessTable::kgpu_set_display(bool)` and `kgpu_display_attached() -> bool`.
  - `kernel_kgpu_set_display(attached: u32)`, extending host adapter 43.
- **Existing tier tests (review I3).**
  - Each site G9 lists switches to `is_device_only()`.
  - The old-host-GL sites (`syscalls.rs:2851–2857`) refuse `Kgpu` with `EINVAL`.
  - Re-grep `BoTier::GpuTexture` before you start, and give any site added since this plan the same decision and its own test.
- **Old-stack GL refused (G1).** On a display machine, every caller of `HostIO::gl_create_context` answers `ENODEV` before calling the host, and writes G1's diagnostic once per process.
- **BO creation.** On a display machine, `WPK_CREATE_GPU_BO` allocates `BoTier::Kgpu` for the four G9 fourccs (`EINVAL` otherwise) and queues `BoCreate { bo, width, height, fourcc }`. That is a `SubmissionKind::BoCreate` record with a 16-byte payload.
  - `MODE_MAP_DUMB` on it is `EINVAL`, as for GPU-tier BOs today.
  - `WPK_CHECK_BO_FORMAT` applies G9's storage rule.
- **BO destruction.** The final release queues `BoDestroy { bo }`. The release happens only once no in-flight submission holds the BO (`InFlight` gains `bos: Vec<BoId>`, each a kernel BO reference taken at submit) and no scanout holds it (Task 8a).
- **Executor storage.** The executor allocates a BO's storage at `BoCreate`, in a device run (G4). A failure there faults the device, not the next context.
- **BO entries in submissions.** The kernel resolves each `KgpuBufferV2` BO entry for the calling process: a DRM file's GEM handle, or a PRIME file (`EBADF`, `ENOENT`).
  - A kgpu BO becomes a record entry `{access | BO, 0 extents, bo}`.
  - A CPU BO with group storage becomes its READ/WRITE extents, pinned with the submission.
  - A CPU BO without group storage is `EINVAL`.
- **Implicit fences.**
  - Before committing, a submission waits for each BO entry's unsignaled fences that are not `ring_ordered_for_kgpu`: writers for READ, every fence for WRITE. The wait is uninterruptible (G8).
  - After it commits, each WRITE entry gets the submission's kgpu fence as an exclusive writer in the BO's `Reservation`, and each READ entry one as a reader.
- **Restart.** `restart_replay()` queues `BoCreate` for every live kgpu BO.
- **Executor.** It keeps a device table `bos: BTreeMap<u32, Bo { width, height, rgb_only }>`. `BoCreate` with a used id, and `BoDestroy` of an unknown one, fault the device (protocol violation). Per submission, it builds the set of listed BOs. Backend:

```rust
fn bo_create(&mut self, bo: u32, width: u32, height: u32, rgb_only: bool) -> Result<(), i32>;
fn bo_destroy(&mut self, bo: u32);
```

- [ ] **Step 1: Write the failing tests.**
  - Kernel:
    - `gpu_bo_on_display_machine_is_kgpu_tier`
    - `gpu_bo_off_display_machine_keeps_old_tier`
    - `unsupported_fourcc_is_einval`
    - `bo_entry_resolves_handle_and_prime_fd`
    - `bo_entry_of_unowned_handle_is_enoent`
    - `cpu_bo_without_group_storage_is_einval`
    - `bo_held_until_submission_retires` (Review focus 5: `GEM_CLOSE` and exit with work in flight; `BoDestroy` follows the `Retired` in the outbox)
    - `write_entry_sets_exclusive_kgpu_fence`
    - `foreign_writer_fence_parks_submit` (a `SwTimeline` writer fence parks it until signaled)
    - `kgpu_writer_fence_does_not_park_kgpu_reader`
    - `restart_recreates_live_bos`
    - One test per converted tier site (I3), named for the operation it guards:
      - `kgpu_bo_owned_map_refused` (`syscalls_owned.rs:1043`) and `kgpu_bo_owned_tier_code` (`:1205`);
      - `kgpu_bo_reports_gpu_tier` (`syscalls.rs:2230`);
      - `addfb2_kgpu_bo_requires_zero_offset` (`:2424`);
      - `kgpu_bo_cpu_paths_refused` (`:13366`, `:13467`);
      - `kms_kgpu_bo_not_cpu_scanned` (`ioctl_kms.rs:1212`);
      - `old_gl_image_paths_refuse_kgpu_bo` (`syscalls.rs:2851–2857`).
    - `old_stack_gl_refused_on_display_machine` (`ENODEV`, one diagnostic, no host call)
  - Executor:
    - `bo_create_destroy_device_table`
    - `duplicate_bo_create_faults_device`
    - `bo_create_oom_faults_device_not_context` (I1)
  - Node: `attach_kms_canvas_throws_on_display_machine`.
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the kernel and executor tests, the Node kgpu tests and `check-abi-version.sh` (PASS). Also run the old stack's `host/test/gbm-*.test.ts`; a machine off G1 is unchanged.
- [ ] **Step 5: Commit** `GPU: Back GPU buffer objects with the kgpu executor`.

### Task 7: BO surfaces, EGLImages and zero on fault (G4, G9, G10)

**Files:**
- Modify:
  - `crates/kgpu-stream/src/lib.rs` (`KGPU_STREAM_VERSION` 17), with a regenerated `kgpu_stream.h`;
  - `crates/gpu-executor/src/{lib.rs,backend.rs,tests.rs}`, `host/src/kgpu/{webgl2-backend.ts,backend.ts,gpu-worker.ts}`, the double;
  - `crates/kandelo-gl/src/egl/{image.rs (new),display.rs,mod.rs,entry.rs}`, `crates/kandelo-gl/src/gles/{texture.rs,framebuffer.rs,draw.rs,cmdbuf.rs,entry.rs}`, `crates/kandelo-gl/src/kgpu.rs` (`Buffer::bo`);
  - `crates/kandelo-gl/src/drm.rs` (new): the driver's own DRM open file, PRIME import, the refcounted handle table and `GEM_CLOSE`, over musl `open`/`ioctl`;
  - `scripts/build-programs.sh`: a `kgpu-egl-image.c` arm (review M3) that links `$SYSROOT/lib/libgbm.a` and `$SYSROOT/lib/libdrm.a` after `libkandelo_gl.a`, and never the old-stack `libEGL.a`/`libGLESv2.a`.
- Create: `programs/kgpu-egl-image.c`.
- Test: stream, executor and driver tests, `host/test/kgpu-host.test.ts`, `apps/browser-demos/test/kgpu-egl-image.spec.ts`.

**Interfaces:**
- **New stream ops.** Each `buffer` is an index of a BO entry in the submission's buffer table.
  - `SurfaceBo = 40 { surface, anchor_buffer, depth_bits, stencil_bits }`: a per-context surface name for a window (G9). The anchor is the window's idle back BO, listed READ, which keys the device depth and stencil storage for (anchor, bits). The surface has no color until `SurfaceColor`.
  - `SurfaceColor = 41 { surface, buffer }`: the surface's color becomes the listed frame BO, listed WRITE, from now until the next `SurfaceColor`. It must be the anchor's size (`EINVAL`). Draws, clears and reads with the surface bound go straight to that BO.
  - The flip of window rendering (G9) is the driver's lowering, so the executor holds no orientation state.
  - `TextureFromBo = 42 { texture, buffer }` and `RenderbufferFromBo = 43 { renderbuffer, buffer }`: the object becomes a sibling of the BO.
  - Destroying a sibling, or re-specifying it (`TextureImage`, `RenderbufferStorage`), ends the sibling relation. A re-specified sibling is a fresh object, which is the orphaning of OES_EGL_image.
- **Executor rules.**
  - Any command that touches a BO-backed object needs that BO in the stream's buffer table: binding, sampling, attaching or clearing a sibling, or binding a window surface (its anchor and its current color BO). Otherwise `EACCES` faults the context.
  - **Zero on fault (G4, C1).** Every command that writes a listed WRITE BO adds that BO to the run's `wrote_bos`: a draw or clear into a window surface's color or into a framebuffer with a sibling attached, and an upload or copy into a sibling.
    - When a check fails, the executor calls `Backend::zero_bo` for each entry in a device run, before anything else runs: another context's record, the presenter, or the shell's posting of readbacks. It then faults the context.
    - A failure of that device run faults the device.
    - Task 3's runs had no BOs. This lands here, with the first BO writes.
  - **Siblings keep their own parameters.** A `TextureBind` of a sibling binds a per-(context, texture) WebGL sampler holding the texture's parameters.
- **Backend:**

```rust
fn surface_bo(&mut self, context: u32, surface: u32, anchor_bo: u32, width: u32, height: u32,
              rgb_only: bool, depth_bits: u8, stencil_bits: u8) -> Result<(), i32>;
fn surface_color(&mut self, context: u32, surface: u32, bo: u32) -> Result<(), i32>;
/// Zero a BO a faulted run wrote (G4).
fn zero_bo(&mut self, bo: u32) -> Result<(), i32>;
fn texture_from_bo(&mut self, context: u32, texture: u32, bo: u32) -> Result<(), i32>;
fn renderbuffer_from_bo(&mut self, context: u32, renderbuffer: u32, bo: u32) -> Result<(), i32>;
```

  - The WebGL 2 backend gives a renderbuffer sibling the BO's texture and attaches it with `framebufferTexture2D`.
  - A BO surface is a framebuffer with the color BO's texture attached at `COLOR_ATTACHMENT0`, and the anchor's depth and stencil renderbuffers.
  - `zero_bo` clears the BO's texture through a scratch framebuffer, with every write mask on and the scissor test off, then puts back what `held` records.
- **The driver's DRM file and handles (G9, review I4):**

```rust
pub struct Handles { /* handle -> (references, BoKey) */ }
impl Handles {
    /// PRIME_FD_TO_HANDLE on the driver's own file; a handle already in the
    /// table (a PRIME reimport) gains a reference instead of a second entry.
    pub fn import(&mut self, prime_fd: i32) -> Result<u32, i32>;
    pub fn retain(&mut self, handle: u32);
    /// GEM_CLOSE when the last reference drops.
    pub fn release(&mut self, handle: u32);
}
```

  - `drm::driver_fd() -> Result<i32, i32>` opens `/dev/dri/renderD128` (`O_RDWR | O_CLOEXEC`) once per process, at first need, on every platform.
  - The EGLImage holds one reference to its handle, and so does each sibling made from it, until the sibling is destroyed or orphaned. So `eglDestroyImage` right after `glEGLImageTargetTexture2DOES` keeps the handle while the texture uses it.
  - The window frames of Tasks 9 and 10 are listed with the library's own fd alias and handle, and never enter this table.
- **Images.**
  - `eglCreateImage`/`eglCreateImageKHR(EGL_LINUX_DMA_BUF_EXT)` takes one plane, offset 0, a modifier that is absent or `DRM_FORMAT_MOD_LINEAR`, and a fourcc that `WPK_CHECK_BO_FORMAT` accepts for the BO.
  - The driver imports the PRIME fd through `Handles::import`, so the caller may close its fd at once.
  - A CPU-tier BO is `EGL_BAD_MATCH` plus one diagnostic (G10). Any other target is `EGL_BAD_PARAMETER`.
- **Format queries.** `eglQueryDmaBufFormatsEXT` returns the four G9 fourccs. `eglQueryDmaBufModifiersEXT` returns `LINEAR` with `external_only` false.
- **Extensions.** `EGL_KHR_image_base`, `EGL_EXT_image_dma_buf_import` and `EGL_EXT_image_dma_buf_import_modifiers` join the display extensions. `GL_OES_EGL_image` joins `GL_EXTENSIONS`, with `glEGLImageTargetTexture2DOES` (target `TEXTURE_2D` only) and `glEGLImageTargetRenderbufferStorageOES`.
  - A sibling's level 0 has the BO's size and format: RGBA/`UNSIGNED_BYTE`, or RGB for `rgb_only`. It is complete per §3.7.10 with the texture's own parameters.
- **Listing BOs.** Each context's command buffer lists, in every submission, the BOs of every sibling and window surface that submission's commands use (`CommandBuffer::use_bo(fd, handle, access)`).
  - A draw that writes to a sibling, or into a window's current frame, lists it WRITE. One that samples a sibling lists it READ.
  - A window's anchor BO is listed READ: it is never written.

- [ ] **Step 1: Write the failing tests.**
  - Stream: `bo_ops_round_trip`, `rejects_version_16_stream`.
  - Executor:
    - `stream_using_unlisted_bo_faults_eacces`
    - `sibling_sampler_params_per_context` (two contexts' siblings of one BO keep their own `MIN_FILTER`)
    - `respecify_orphans_sibling`
    - `surface_color_renders_into_listed_bo` (after a clear, the BO, not a copy, holds the color)
    - `surface_color_size_mismatch_einval`
    - `depth_shared_across_frame_bos_by_anchor` (three `SurfaceColor`s, one depth storage)
    - `anchor_never_written`
    - `faulted_run_bo_writes_zeroed`: a run draws into a window frame and into a sibling, then a scripted refusal fails its check. Each BO reads all zeros to another context's sampling, to the presenter (a scanout of the frame BO), and to the run's own readback, which is dropped. The other context's data never appears, and the zeroing happened before the next record ran.
    - `zero_failure_faults_device`
  - Node: Task 3's `refused_bind_leaks_nothing`, extended with a draw into a listed sibling BO after the refused bind. The sibling reads zero after the fault.
  - Driver:
    - `dma_buf_image_imports_prime_fd_once`
    - `caller_may_close_dmabuf_fd_after_create`
    - `destroy_image_keeps_handle_while_sibling_lives`: `GEM_CLOSE` happens only after the texture is deleted.
    - `prime_reimport_shares_one_handle`: two images of one dma-buf share a handle. Destroying one image and its sibling leaves the other working, and the last release closes.
    - `cpu_tier_dmabuf_bad_match`
    - `each_submission_lists_its_bos`
    - `dmabuf_queries_make_no_kgpu_call`
  - Node, with `programs/kgpu-egl-image.c` on a display machine:
    - The parent makes a 64x64 ARGB8888 GPU BO with `gbm_bo_create`, imports it as an EGLImage renderbuffer, clears it red, and sends its PRIME fd over a socketpair (`SCM_RIGHTS`).
    - The forked child imports it as an EGLImage texture, draws it into a pbuffer and reads 255 0 0 255.
    - Both print `image ok`.
  - Browser `kgpu-egl-image.spec.ts`: the same, on three engines.
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the native, Node and browser tests (PASS).
- [ ] **Step 5: Commit** `GPU: Share kgpu buffers between processes through EGLImages`.

### Task 8a: KMS display records in the ring, vblank latching and the down mode (G1, G6, G8)

**Files:**
- Modify:
  - `crates/shared/src/kgpu.rs` (the `DisplayOp` payload codec);
  - `crates/runtime-core/src/dri/{mod.rs,atomic.rs,ioctl_kms.rs,cursor.rs,kgpu/mod.rs}`;
  - `crates/gpu-executor/src/{lib.rs,tests.rs}`: decode display records and keep the device CRTC state. Presenting them is Task 8b, so until then a `Vblank` answer applies the state without drawing;
  - `host/src/kgpu/{gpu-worker.ts,kgpu-host.ts,protocol.ts}`: the vblank clock and `ge_vblank` calls, with no frames yet;
  - `host/src/kernel-worker.ts`: on a display machine, no `VblankClock` and no `host_kms_*` presenter, except the down mode below; stats slots 5, 6, 8 and 9.
- Create: `programs/kgpu-kms-dumb.c`.
- Test: `crates/runtime-core` (new `dri/kgpu/display_tests.rs`), executor tests, `host/test/kgpu-display.test.ts` (new).

**Interfaces:**
- **The payload.** `DisplayOp`, in a `SubmissionKind::Display` record whose `seqno` is the kernel's display sequence (`display_seq`, from 1):
  - `Scanout { crtc, source: Kgpu { buffer } | Cpu { buffer, fourcc, pitch, offset }, src_x, src_y, src_w, src_h, mode_w, mode_h }`. `buffer` indexes the record's buffer table: a BO entry, or a CPU BO's READ extents.
  - `Dark { crtc }`.
  - `Gamma { crtc, entries: 0 | 256, lut: [u16; 768] }`.
  - `Cursor { crtc, buffer: u32 | NONE, width, height, x, y, hot_x, hot_y }`.
- **Kernel, on a display machine:**
  - The commit engine's apply step queues `DisplayOp`s where it now calls `kms_set_fb`, `kms_set_gamma` and `kms_cursor`. `kms_addfb` and `kms_rmfb` are not called.
  - A display record goes into the same outbox, after every submission committed before the commit applied. So a flip never overtakes the rendering it shows.
  - Each scanout and cursor holds BO references. They are released when a later display record replacing it has been applied (Review focus 5).
  - `queue_display` while the device is down queues nothing. `restart_replay()` then queues the current scanout, gamma and cursor.
- **Vblank.** A `Vblank` completion `{ context: crtc, seqno: applied_display_seq, time_us }` calls the new `dri::retire_kgpu_vblank(host, applied_seq, time_us)`.
  - It ticks the counter, as `retire_vblank` does.
  - It completes a pending commit only when that commit's display seq is at most `applied_seq`. A commit still behind the GPU worker's backlog stays pending.
  - While the device is down, `kernel_vblank_elapsed` completes every pending commit, since no executor exists to apply them.
- **Fences.** The plane rules ("IN_FENCE_FD", and implicit writers without one) treat `ring_ordered_for_kgpu` fences as satisfied for display records (G8).
- **The down mode (G6, moved here from Task 4, review M3).** `KgpuHost` gains `onDown()` and `onUp()` callbacks. While its state is `down` or `resetting` on a display machine, the kernel worker runs its `VblankClock` in timer-only mode, calling `kernel_vblank_elapsed` with no presentation. It stops on restart.
- **Executor.** `Executor::vblank(time_us, out) -> usize` applies the display records received since the last vblank to the device CRTC state. It answers one `Vblank` completion with the highest display seq applied. Task 8b adds the drawing.
- **Shell.**
  - It runs `VblankClock` (`host/src/dri/vblank-clock.ts`, unchanged) and calls `ge_vblank` at each vblank, inside the `#pumping` guard (review M4).
  - It copies the kernel worker's rule that does not use `requestAnimationFrame` on WebKit (`kernel-worker.ts`, the constructor's "WHY not on WebKit" block), sharing one helper, `vblankFrameScheduler(scope)`, moved into `vblank-clock.ts` (review M1).
  - `time_us` is on the kernel worker's `performance.now()` timeline, with `GpuWorkerInit.kernelTimeOrigin` giving the offset.
  - On Node and with the null backend, the same clock runs over its timer (G13).

- [ ] **Step 1: Write the failing tests.**
  - Kernel:
    - `display_machine_queues_scanout_not_host_import`
    - `flip_record_follows_render_submit_in_ring`
    - `flip_completes_at_vblank_applying_its_seq`
    - `vblank_behind_backlog_delays_flip`
    - `kgpu_writer_fence_does_not_delay_latch`
    - `dark_crtc_queues_dark`
    - `gamma_record_carries_lut`
    - `scanout_holds_bo_until_replacement_applied` (Review focus 5)
    - `restart_replays_display_state` (Review focus 3)
    - `submit_parked_on_out_fence_completes_while_device_down` (review M6). A submission whose BO entry carries a KMS out-fence as writer parks. The device goes down, and the timer vblank completes the commit and its out-fence. The submission then commits, or answers `EIO` if the context was lost in the reset, and never hangs.
  - Executor: `display_records_apply_in_ring_order`, `vblank_reports_highest_applied_seq`.
  - Node (`kgpu-display.test.ts`, display machine, null backend):
    - `programs/kgpu-kms-dumb.c` sets a mode on a dumb buffer, does 30 page flips with events and a `WAIT_VBLANK`, sets a gamma ramp and a cursor, and prints each event's sequence and time. Sequences increase by 1, and times are 16.7 ± 4 ms apart.
    - `flip_completes_while_device_down` (Review focus 3). Kill the GPU worker mid-flip with the restart policy exhausted (four resets): the pending flip's event still arrives, from the timer vblank.
    - `vblank_scheduler_skips_raf_on_webkit` (the shared helper, with a WebKit scope stub).
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the native tests, `kgpu-display.test.ts` and the old stack's `host/test/dri-kms-*.test.ts`, which are unchanged because they run off G1.
- [ ] **Step 5: Commit** `GPU: Queue KMS display effects in the kgpu ring`.

### Task 8b: The executor's presenter and the display sink (G2, G13, review I7)

**Files:**
- Modify:
  - `crates/gpu-executor/src/{presenter.rs (new),scanout.rs (new),lib.rs,backend.rs,wasm.rs,tests.rs}`;
  - `host/src/kgpu/{gpu-worker.ts,kgpu-host.ts,webgl2-backend.ts,null-backend.ts,protocol.ts}`;
  - `host/src/browser-kernel-host.ts` (`gpuDisplay`);
  - `host/src/kernel-worker.ts` (stats slots 0–4 and 7).
- Create: `host/src/kgpu/display-sink.ts`, `apps/browser-demos/test/kgpu-kms.spec.ts`.
- Test: executor tests, `host/test/kgpu-display.test.ts`, `kgpu-kms.spec.ts`.

**Interfaces:**
- **Executor, `presenter.rs`.**
  - `Executor::vblank` now composes a frame when anything changed since the last present: the scanout source or its BO's rendering (a stream that lists it WRITE), cursor, gamma, or the display size. A CPU scanout counts as changed every vblank, since the old presenter presents the whole plane each vblank.
  - Composition is one device run (G4): `check()`, the uploads, `present`, then `check()`.
- **CPU scanout conversion runs in the present shader, chosen by Rust (review I7).**
  - The raw plane bytes are uploaded as they are, read once by the shell from the CPU BO's extents in the group backing into a WebGL texture. They never pass through executor memory, so the 16 MiB executor ceiling (`protocol.ts`) is not raised.
  - `scanout.rs` maps each ADDFB2 fourcc to a `ScanoutDecode`: the upload format and type, and the shader variant that unpacks it.
    - The 32-bit formats upload as `RGBA8UI`, and the variant reorders the bytes.
    - `RGB565` uploads as `R16UI`, `R8` as `R8`, and `GR88` as `RG8`.
    - The four 2101010 orders upload as `R32UI` and unpack in the shader.
    - The two 16161616F formats upload as `RGBA16F` from `HALF_FLOAT`.
  - Each variant matches `host/src/dri/scanout-format.ts` bit for bit, 10-bit and half-float reduced to 8 bits per channel as the architecture states.
  - The gamma LUT is applied as `host/src/dri/kms-gamma.ts` `kmsCrtcOutput` does, from a 256x3 `R16UI` LUT texture. The cursor is composited as `cursor-plane.ts` does.
- **Backend:**

```rust
pub enum ScanoutDecode { /* one variant per upload/shader pair above */ }
pub enum PresentSource { Black, Kgpu(u32 /*bo*/), Cpu(ScanoutDecode) }
pub struct Present { pub source: PresentSource, pub src: [u32; 4], pub mode: [u32; 2],
                     pub cursor: Option<[i32; 4] /*x, y, w, h after hotspot*/>, pub gamma: bool,
                     pub display: [u32; 2] }
/// Upload a CPU plane straight from group-backing extents (the shell reads them).
fn scanout_upload(&mut self, src: &[Extent], decode: ScanoutDecode, width: u32, height: u32, pitch: u32) -> Result<(), i32>;
fn cursor_upload(&mut self, src: &[Extent], width: u32, height: u32) -> Result<(), i32>;
fn gamma_upload(&mut self, lut: Option<&[u16; 768]>);
/// Draw the frame; Ok(true) if a frame was drawn into the default framebuffer.
fn present(&mut self, present: &Present) -> Result<bool, i32>;
```

  - The WebGL 2 backend draws into the default framebuffer, letterboxed to `display` with the mode's aspect, then clears `held`'s record of what it rebound.
  - The null backend draws nothing but returns `Ok(true)`, so the frame path runs on Node (review M1).
- **Shell.**
  - After a present that returned true, the shell posts `{type: "frame", sequence, bitmap}` on the session port, unless the previous frame is unacknowledged; then this one is skipped.
  - `bitmap` is `transferToImageBitmap()` of the worker's canvas, or `null` with the null backend.
- **`KgpuHost`.**
  - It relays frames to `gpuDisplay.port` and acknowledgements back, and drops a failed session's frames.
  - It forwards `{type: "display-size", width, height}` from `setKmsDisplaySize` to the worker.
  - It writes stats slots 0–4 and 7 (presenter 4 = kgpu) from vblank completions.
- **Sink.** `attachKgpuDisplaySink(canvas: HTMLCanvasElement | OffscreenCanvas, port: MessagePort): () => void`. It checks sequences, shows each frame with `transferFromImageBitmap`, acknowledges it, and closes each bitmap.

- [ ] **Step 1: Write the failing tests.**
  - Executor:
    - `presenter_redraws_only_on_change_for_kgpu_bo`
    - `scanout_decode_for_every_addfb2_format`
    - `cpu_scanout_never_copies_into_executor_memory` (the recording backend asserts that `scanout_upload` gets extents, and executor heap growth stays under 64 KiB at 3840x2160)
    - `gamma_lut_upload_on_change_only`
    - `cursor_composited_with_hotspot`
    - `presenter_runs_after_check` (now live)
    - `present_failure_faults_device` (I1)
  - Node (`kgpu-display.test.ts`, display machine, null backend):
    - `hidden_page_keeps_vblank_rate` (review M1). `requestAnimationFrame` is stubbed as present but never firing, so `VblankClock`'s absent-frame timer must take over. Vblanks stay 16.7 ± 4 ms apart.
    - `sink_backpressure_skips_frames` (review M1). The null backend's frame token makes frames post. The sink never acknowledges: exactly one frame message is outstanding, later presents are skipped, and vblanks continue.
  - Browser `kgpu-kms.spec.ts`, three engines:
    - The page attaches the sink to a canvas and runs `kgpu-kms-dumb`.
    - The test reads the sink canvas (drawn into a 2D canvas) and checks the dumb buffer's colors exactly at four points, with gamma applied, and the cursor's pixel at its hotspot.
    - A format matrix (a second run with `--formats`) puts one patch of each ADDFB2 format on screen, and each patch's pixels match `scanout-format.ts`'s conversion of its bytes exactly.
    - Flip events arrive at about 60 Hz, at least 25 in 0.5 s.
    - Frame pacing and the relay's per-frame cost (capture to sink `transferFromImageBitmap`) are recorded per engine, for Open decision 3.
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the native tests, `kgpu-display.test.ts` and `kgpu-kms.spec.ts` on three engines.
- [ ] **Step 5: Commit** `GPU: Present KMS scanout from the GPU worker`.

### Task 9: EGL on GBM, with direct, y-flipped window rendering (G9, G11, G12)

**Files:**
- Modify:
  - `crates/kandelo-gl/src/egl/{display.rs,config.rs,surface.rs,window.rs (new),native/gbm.rs (new),native/mod.rs (new),entry.rs,tests.rs}`;
  - `crates/kandelo-gl/src/gles/{state.rs,draw.rs,framebuffer.rs,texture.rs,entry.rs,uniform.rs}` (the flip lowering);
  - `crates/kandelo-glsl/src/emit/*` (`_gFlip`; `kandelo_glsl::FLIP_UNIFORM`);
  - `crates/kgpu-stream/src/lib.rs` (`KGPU_STREAM_VERSION` 18: the RGB8 `SurfaceCreate` format and `COPY_FLIP_Y`; the reported uniform-vector limits become 254 and 222);
  - `crates/gpu-executor/src/{lib.rs,tests.rs}` and `host/src/kgpu/webgl2-backend.ts` (flipped copies);
  - `crates/kandelo-gl/src/lib.rs` (`#![feature(linkage)]`), and `crates/kandelo-gl/build-archive.sh` if flags change;
  - `scripts/build-programs.sh` (link `libgbm.a` and `libdrm.a` for `kgpu-egl-gbm*.c`).
- Create: `programs/kgpu-egl-gbm.c`, `apps/browser-demos/test/kgpu-egl-gbm.spec.ts`.
- Test: `crates/kandelo-gl/src/egl/tests.rs` (a fake native layer), `host/test/kgpu-display.test.ts`, `host/test/kgpu-gl-link.test.ts`.

**Interfaces:**
- **Consumes:**
  - Task 0's result: `extern_weak` works, or this task does not start.
  - Task 7's `SurfaceBo`, `SurfaceColor` and `CommandBuffer::use_bo`.
  - The GBM hooks:
    - `_wpk_gbm_device_metadata(native, *fd, *identity)` (contract: its definition, `libc/glue/libgbm_stub.c:158`) and `_wpk_gbm_device_acquire_fd`;
    - `_wpk_gbm_surface_metadata(window, *width, *height, *format, *flags)` (contract: `libgbm_stub.c:275`);
    - `_wpk_gbm_window_acquire`, `_wpk_gbm_window_prepare`, `_wpk_gbm_window_finish(lease, accepted)`, `_wpk_gbm_window_release` and `_wpk_gbm_window_release_pending` (`gbm_window.h`).

    `native/gbm.rs` declares all of them `extern_weak`.
- **Produces, in `native/gbm.rs`:** `#[repr(C)] struct GbmFrame { fd: i32, handle: u32, width: u32, height: u32, format: u32, pitch: u32, owner: *mut c_void, bo_owner: *mut c_void }`, mirroring `wpk_gbm_frame`, with `size_of` and `offset_of!` asserts for wasm32 (review M5). Also a `#[repr(C)] struct GbmRetirement { live: *mut c_void, retired: *mut c_void }`.
- **Produces, in `native/mod.rs`:** `trait Native` (acquire, prepare, finish, release, metadata), so the EGL tests drive a fake, and `GbmNative` over the hooks.
- **Displays.**
  - `eglGetPlatformDisplay(EGL_PLATFORM_GBM_KHR, gbm_device*, NULL)`, and `eglGetDisplay(native)` when `_wpk_gbm_device_metadata` accepts it, give one display per live GBM device (by identity).
  - A device the hook refuses is `EGL_BAD_PARAMETER`. Without libgbm linked, the platform is `EGL_BAD_PARAMETER`.
  - The client extensions gain `EGL_KHR_platform_gbm` and `EGL_MESA_platform_gbm`.
- **Configs.** On GBM and Wayland displays there are six:
  - IDs 1–3 are today's RGBA8 configs with `EGL_NATIVE_VISUAL_ID = DRM_FORMAT_ARGB8888`.
  - IDs 4–6 are RGB8, alpha 0, with `DRM_FORMAT_XRGB8888`, depth and stencil 0/0, 24/0 and 24/8.
  - All six have `EGL_SURFACE_TYPE = EGL_PBUFFER_BIT | EGL_WINDOW_BIT`, without `EGL_SWAP_BEHAVIOR_PRESERVED_BIT` (G11).
  - The surfaceless display keeps its three, with the bit.
  - IDs 4–6 also make pbuffers, with RGB8 storage. `SurfaceCreate` gains a `format` word, 0 for RGBA8 and 1 for RGB8 (`kgpu_stream::SURFACE_RGB8`); any other value is `EINVAL`. This is stream version 18.
- **Window surfaces.** `eglCreateWindowSurface` and `eglCreatePlatformWindowSurface(gbm_surface*)`:
  - The config's visual must equal the GBM surface's format (`EGL_BAD_MATCH`).
  - **CPU fronts are refused (G12, review I8).** Flags that include `GBM_BO_USE_WRITE`, `GBM_BO_USE_LINEAR` or `GBM_BO_USE_CURSOR` give `EGL_BAD_MATCH` with G12's diagnostic, before any lease is taken.
  - `_wpk_gbm_window_acquire` takes the lease and gives the idle back frame, the window's anchor (G9). The driver encodes `SurfaceBo` with it at first make-current. `EGL_BAD_NATIVE_WINDOW` comes for an unknown surface, and `EGL_BAD_ALLOC` for `EBUSY`.
  - The surface may be current with any context. The "first context" limit remains for pbuffers only.
  - Frames are listed through the driver's alias from `_wpk_gbm_device_acquire_fd`, with libgbm's handles, which the driver never closes (G9).
- **A frame's buffer (G9).** The first command of a frame that needs the color buffer calls `_wpk_gbm_window_prepare`, then encodes `SurfaceColor` with the frame's BO. The commands that need it are a draw, clear, read or copy with the window bound, or the swap.
  - `EBUSY` makes those commands do nothing (they are skipped, with no GL error) and is retried at the next one.
  - A frame whose BO is not a kgpu BO would be a libgbm contract break. The driver gives `EGL_BAD_ALLOC` at the swap, calls `_wpk_gbm_window_finish(lease, 0)` and writes a diagnostic.
- **`eglSwapBuffers` on a GBM window**, in order:
  1. The throttle wait for swap N−2's seqno (G11).
  2. Reserve the frame's buffer if none is reserved yet. Still `EBUSY` gives `EGL_BAD_ALLOC` (Review focus 2).
  3. Submit the frame's commands, which list the frame BO WRITE.
  4. `_wpk_gbm_window_finish(lease, 1)`, or 0 on any failure. Nothing is copied.

  `EGL_SWAP_BEHAVIOR` is `EGL_BUFFER_DESTROYED`. `eglSwapInterval` stores [0, 1] with no effect on GBM.
- **Y-flipped rendering (G9).** Each obligation is lowered by the driver whenever the draw framebuffer is a window surface.
  - The flipped values are sent only when the target's orientation or height changes:
    - the `_gFlip` uniform;
    - viewport and scissor y;
    - the inverted `frontFace`.
  - The emitter writes `_gFlip` into the vertex wrapper next to F11's `_gDepth`, and rewrites `gl_FragCoord.y`, `dFdy` and `gl_PointCoord`, as G9 gives them.
  - Reads stage and reverse rows. `TextureCopy` and `TextureCopySub` from a window carry `COPY_FLIP_Y` (stream version 18), and the executor honors it as G9 says.
  - Framebuffer objects, pbuffers and siblings are never flipped.
- **Fork.**
  - A fork child's first EGL entry releases each inherited window lease with `_wpk_gbm_window_release_pending`, outside the atfork handler, before answering as uninitialized.
  - Each capsule passed to it lives in a process-global static list until both its fields clear (`gbm_window.h`, review M5).
- **Link.** `kgpu-gl-link.test.ts` gains `links_without_libgbm`: a surfaceless program links with no unresolved symbol, and its imports list is unchanged.

- [ ] **Step 1: Write the failing tests.**
  - Driver, with the fake native layer:
    - `gbm_platform_display_per_device`
    - `window_config_visual_mismatch_bad_match`
    - `frame_buffer_reserved_at_first_color_use` (prepare is called at the first draw, not at make-current or the swap)
    - `swap_order_submit_finish_no_copy` (the decoded stream holds no copy op)
    - `swap_behavior_destroyed`: `EGL_SWAP_BEHAVIOR` queries `EGL_BUFFER_DESTROYED`, and `eglSurfaceAttrib(EGL_SWAP_BEHAVIOR, EGL_BUFFER_PRESERVED)` is `EGL_BAD_MATCH`
    - `window_configs_lack_preserved_bit`
    - Flip obligations, one native test each:
      - `flip_negates_clip_y` (emitter: the vertex wrapper multiplies by `_gFlip.x`; glslang validates it)
      - `flip_viewport_and_scissor_y` (stream: `y' = H - (y + h)`)
      - `flip_inverts_front_face` (stream: CCW sends CW, culling `BACK` unchanged)
      - `flip_frag_coord_y` (emitter)
      - `flip_dfdy_sign` (emitter; `fwidth` unchanged)
      - `flip_point_coord_t` (emitter)
      - `flip_read_pixels_rows` (driver: a 4x2 window read returns GL's bottom row first)
      - `flip_copy_tex_image_rows` and `flip_copy_tex_sub_image_rows` (driver sends `COPY_FLIP_Y`; executor over the recording backend reverses rows)
      - `flip_polygon_offset_unchanged` (stream: same factor and units)
      - `fbo_and_pbuffer_never_flipped`
      - `flip_uniform_sent_only_on_change`
      - `reported_uniform_vectors_254_222`
    - `cpu_front_surface_flags_bad_match` (I8: each of WRITE, LINEAR and CURSOR)
    - `gbm_frame_layout_matches_c` (M5: compiled against `gbm_window.h` by a C size probe in the link test)
    - `retirement_capsule_globally_reachable`
    - `swap_without_free_slot_bad_alloc` (Review focus 2: draws before the swap are skipped, and the swap is `EGL_BAD_ALLOC`)
    - `swap_throttles_to_two_in_flight`
    - `window_surface_current_with_second_context`
    - `fork_child_releases_inherited_window_lease`
    - `six_configs_on_gbm_three_surfaceless`
    - `queries_make_no_device_calls` (extended)
  - Link: `links_without_libgbm`.
  - Node (display machine, double): `programs/kgpu-egl-gbm.c` does the following and prints `gbm ok`:
    - opens `card0`, makes a GBM device and an XRGB8888 GBM surface at the mode size, then a GBM EGL display, a window surface and an ES2 context;
    - renders 60 frames whose clear color encodes the frame number;
    - for each frame: `eglSwapBuffers`, `gbm_surface_lock_front_buffer`, `drmModeAddFB2`, then `SETCRTC` for the first frame and `PAGE_FLIP` with an event after, waits for the event, and releases the previous front.
    - Frame 61 draws a red quad in GL's lower-left quadrant, culled and unculled triangles of each winding, and a `gl_FragCoord.y` gradient, then reads back 1x1 at GL (0, 0) and prints the pixel.
  - Browser `kgpu-egl-gbm.spec.ts`, three engines:
    - The sink shows the last frame's color, the red quad in the screen's lower left, the gradient dark at the bottom, and the expected triangles culled. That checks every flip obligation through KMS.
    - The read-back pixel is red.
    - The 60 flips take 0.9–1.5 s.
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the driver tests, both vitest files and the spec on three engines (PASS).
- [ ] **Step 5: Commit** `GPU: Render EGL windows on GBM with kandelo-gl`.

### Task 10: EGL on Wayland (G11, G12)

**Files:**
- Modify: `crates/kandelo-gl/src/egl/{native/wayland.rs (new),display.rs,window.rs,entry.rs,tests.rs}` and `scripts/build-programs.sh` (the `kgpu-egl-wayland.c` arm links `libwayland-server`, `libwayland-client`, `libwayland-egl`, `libffi`, `libgbm` and `libdrm`, as `wl_smoke.c` does).
- Create: `programs/kgpu-egl-wayland.c`, `apps/browser-demos/test/kgpu-egl-wayland.spec.ts`.
- Test: driver tests, `host/test/kgpu-display.test.ts`.

**Interfaces:**
- **Consumes.**
  - The `wayland-native.h` hooks: `_wpk_wl_display_metadata`, `_wpk_wlegl_acquire`, `_wpk_wlegl_prepare`, `_wpk_wlegl_prepare_present`, `_wpk_wlegl_finish(lease, present)`, `_wpk_wlegl_release`, `_wpk_wlegl_release_inherited`, `_wpk_wlegl_drain_deferred` and `_wpk_wl_log_drain_deferred`.
  - The libwayland-client calls for frame callbacks: `wl_display_create_queue`, `wl_proxy_create_wrapper`, `wl_proxy_set_queue`, `wl_proxy_marshal_flags`, `wl_proxy_add_listener`, `wl_display_dispatch_queue`, `wl_proxy_destroy` and `wl_event_queue_destroy`.

  All are `extern_weak`.
- **Produces, in `native/wayland.rs`:** `#[repr(C)] struct WlEglFrame { fd: i32, handle: u32, width: u32, height: u32, owner: *mut c_void, bo_owner: *mut c_void }`, mirroring `wpk_wlegl_frame`, which has no format or pitch, unlike `wpk_gbm_frame`. It has its own size and offset asserts (review M5).
- **Produces:** the strong definitions of the weak hooks `libwayland-egl` calls.
  - `_wpk_egl_window_retarget(egl_window) -> int` marks the window surface's back for re-acquisition at its next use, returning 1.
  - `_wpk_egl_request_native_drain()` sets a flag. The driver's next EGL entry, outside its lock, then runs both drain hooks.
- **Displays.** `eglGetPlatformDisplay(EGL_PLATFORM_WAYLAND_KHR, wl_display*)`, and `eglGetDisplay` of a display `_wpk_wl_display_metadata` accepts. The client extensions gain `EGL_KHR_platform_wayland` and `EGL_EXT_platform_wayland`. The driver's own imports use its render-node file (Task 7). Window frames are listed with libwayland-egl's `frame.fd` and handle, which the driver never imports or closes (G9).
- **Window surfaces.** These take `wl_egl_window*`.
  - The idle back from `_wpk_wlegl_acquire` is the anchor (G9). It is re-acquired after a retarget (a resize applied between frames), which gives a new anchor and new depth storage.
  - `EGL_WIDTH`/`EGL_HEIGHT` report the attached size.
  - Rendering is direct and y-flipped as on GBM (Task 9's lowering).
- **A frame's buffer.** The first command of a frame that needs the color buffer calls `_wpk_wlegl_prepare_present`, then encodes `SurfaceColor` with the front frame it returns. The hook itself dispatches the private queue until a front is released (Review focus 2).
  - From then until the swap, libwayland-egl holds the window active and refuses `wl_egl_window_resize` (G9's recorded boundary).
- **`eglSwapBuffers`**, in order:
  1. The throttle (G11).
  2. With interval 1, a wait on the private queue for the previous present's frame callback.
  3. Reserve the frame's buffer if no command did.
  4. Submit the frame's commands, which list the front WRITE.
  5. Request `wl_surface.frame` on a wrapper of the window's `wl_surface` (`wl_egl_window.surface`).
  6. `_wpk_wlegl_finish(lease, 1)`, which attaches and commits. On failure, `EGL_BAD_SURFACE` and `_wpk_wlegl_finish(lease, 0)`.

  Nothing is copied. `EGL_SWAP_BEHAVIOR` is `EGL_BUFFER_DESTROYED` (G11).
- **The test compositor**, `programs/kgpu-egl-wayland.c`, forks.
  - The parent runs a minimal `libwayland-server` compositor with `wl_compositor` and `zwp_linux_dmabuf_v1` (version 3; one plane; `create_immed`).
    - It imports each committed buffer as an EGLImage texture on a GBM EGL display.
    - It draws it full-screen into its GBM window, page-flips with events, and sends the frame callbacks and `wl_buffer.release` after each flip.
  - The child connects over the socketpair (`WAYLAND_SOCKET`). It makes a 256x256 `wl_egl_window` and an ES2 context, and draws 30 frames of a vertical gradient with interval 1. It then resizes to 128x128 (after a swap, before the next frame's first draw) and draws 10 more.
  - Each side prints `ok`.

- [ ] **Step 1: Write the failing tests.**
  - Driver, with a fake Wayland native layer:
    - `wayland_platform_display`
    - `wlegl_frame_layout_matches_c` (M5)
    - `frame_reserved_at_first_color_use`
    - `swap_order_frame_wait_submit_frame_request_finish` (no copy op in the stream)
    - `swap_behavior_destroyed`
    - `resize_mid_frame_dropped_as_recorded` (the fake hook refuses a resize while active; the driver keeps the old size and writes no error)
    - `interval_zero_skips_frame_wait`
    - `retarget_reacquires_back_next_frame`
    - `native_drain_runs_outside_lock`
    - `unreleased_fronts_block_only_client` (Review focus 2: the fake's prepare blocks; no other driver state is locked meanwhile)
    - `links_without_libwayland` (link test)
  - Node (display machine): `kgpu-egl-wayland` exits 0 with both `ok` lines. Its client's 30 swaps take at least 0.4 s, which shows frame throttling.
  - Browser `kgpu-egl-wayland.spec.ts`, three engines: the sink shows the gradient top-down (the top row darker, as the client drew it), then the 128x128 frame.
- [ ] **Step 2: Run and confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the driver tests, the Node test and the spec on three engines (PASS).
- [ ] **Step 5: Commit** `GPU: Render EGL windows on Wayland with kandelo-gl`.

### Task 11: dEQP-EGL on kgpu, three-engine validation and docs

**Files:**
- Modify:
  - `packages/registry/graphics-cts-kgpu/{build-graphics-cts-kgpu.sh,package.toml,README.md}`: also build `deqp-egl`, link `libgbm.a` and `libdrm.a`, and keep the import check, which must now allow only `kandelo.kgpu.v2`;
  - `packages/registry/graphics-cts-kgpu/src/tcuKandeloSurfacelessPlatform.cpp`: add a GBM native display and window factory on `/dev/dri/renderD128`, written for this package from the dEQP platform API, beside the surfaceless one;
  - `tests/graphics/cts-plan.mjs` (`CTS_STACKS.kgpu.suites` gains `egl`), `scripts/run-graphics-cts.sh` if needed (display machine for `egl`);
  - docs: `docs/graphics/kgpu-conformance.md`, `docs/architecture.md`, `docs/browser-support.md`, `docs/program-extensions.md`, `docs/plans/2026-11-27-rust-gpu-driver-design.md` (slice 5 as built).

- [ ] **Step 1: Rebuild** `graphics-cts-kgpu` (`./run.sh partial` with the image and package named, per the package contract).
- [ ] **Step 2: Run dEQP-EGL `--stack kgpu`** through agent-job, Firefox, then WebKit, then Chromium, one engine at a time, these families:

  ```
  info  functional.client_extensions  functional.get_proc_address
  functional.choose_config  functional.query_config
  functional.create_context  functional.query_context
  functional.create_surface  functional.query_surface
  functional.surfaceless_context
  functional.swap_buffers  functional.preserve_swap  functional.resize
  functional.color_clears  functional.render
  functional.fence_sync  functional.reusable_sync
  functional.image
  functional.robustness.create_context  functional.robustness.negative_context
  functional.negative_api  functional.multithread  functional.thread_cleanup
  ```

  **Reset-provoking robustness cases run last and separately (review I9).**
  - These cases provoke a real GPU reset, which risks hanging the host GPU and can make Chromium block 3D APIs for the rest of its run. Every `functional.robustness.reset_context.*` case (52 of the pinned inventory's 58 robustness cases) is therefore excluded from the main runs above.
  - The review names infinite-loop shader cases; the pinned inventory has no `infinite_loop` group (checked: 0 of 58), so the reset-provoking set is `reset_context`.
  - After each engine's other families finish, run `functional.robustness.reset_context` alone, in a fresh browser profile (a new Playwright context and browser launch).
  - Record per engine whether the host GPU recovered, and what each case reported.

  **These families cross-check G9's direct, y-flipped window rendering.**
  - The window-surface cases of `color_clears`, `render`, `create_surface`, `query_surface`, `swap_buffers` and `resize` read windows back through `glReadPixels` (flip obligations, every frame a new BO).
  - `image`'s dma-buf and renderbuffer cases cover unflipped siblings.
  - `preserve_swap`'s window cases are expected NotSupported, since no window config has `EGL_SWAP_BEHAVIOR_PRESERVED_BIT` (G11); its pbuffer cases run.

  Triage as slice 4b Task 6 did. A driver or executor defect is fixed at its layer with a test. A boundary (WebGL 2, or G10) is recorded with dEQP's case name. A NotSupported must carry dEQP's reason; `reusable_sync`, and `image` cases from GL textures or renderbuffers, are expected NotSupported. An engine defect follows the runtime-workaround rules. `sharing`, `buffer_age`, `partial_update`, `wide_color`, `hdr_metadata`, `get_frame_timestamps`, `mutable_render_buffer` and the native mapping families are not run; say why in the record.
- [ ] **Step 3: Rerun dEQP-GLES2 `all`** (except `performance` beyond its five `#000` chunks, as in slice 4b Task 7) on Firefox, WebKit and Chromium, because G4 changed every call's error handling. Then the F13 set:
  - `performance.blend#000` and `performance.texture#000` on Chromium, with no context loss in the run's diagnostics;
  - `performance.texture#000` then `stress.draw` in one WebKit browser, at 22/22;
  - `functional.flush_finish` on three engines.

  Any new Fail is triaged as in Step 2.
- [ ] **Step 4: Run and record exactly what ran.**
  - `scripts/dev-shell.sh cargo test -p kgpu-stream -p kandelo-gpu-executor -p kandelo-gl -p kandelo-glsl -p runtime-core -p wasm-posix-shared -p wasm-posix-program-abi --target aarch64-apple-darwin`
  - `scripts/dev-shell.sh bash -c 'cd host && npx vitest run test/kgpu-*.test.ts'`
  - Every `apps/browser-demos/test/kgpu-*.spec.ts` (not the bench) on three engines, one run at a time.
  - `scripts/dev-shell.sh bash scripts/check-abi-version.sh` and `scripts/dev-shell.sh cargo xtask dump-abi --check`.
  - `./run.sh test browser-memory` through agent-job. Slice 5 adds the GPU worker's display canvas, restart and the relay, which are device lifecycle; R20's waiver covered slices 1–3 only.
  - Manual: `./run.sh browser`, opening a page that runs `kgpu-egl-gbm` on a display machine, in Firefox. This is the user-visible display path; record what was seen.
- [ ] **Step 5: Docs.**
  - **Architecture**, kgpu section:
    - completion (G3), error checks (G4), readbacks (G5), loss and restart (G6);
    - fences (G8), BOs (G9), presentation (G1, G2), and the GBM and Wayland platforms (G11, G12).
    - Known gaps: remove "Termination in browsers", "Restart is not public", "Lost-context status", "`glFinish` waits for issue", and "Surfaceless and pbuffer only". Add G1's per-machine scope, G10, the pbuffer first-context limit, `glFinish`'s pins held to completion, `EGL_BUFFER_PRESERVED` unsupported on windows, the idle back BO each window keeps, and the dropped mid-frame Wayland resize (G9). Keep the rest.
  - **Browser support:** the kgpu display relay, and the engines it ran on.
  - **Conformance doc:** EGL per family and engine, and the GLES2 reruns.
  - **Design doc:** slice 5 as built, with G0–G13 and any deviations.
- [ ] **Step 6: Commit** `Docs: Record kgpu presentation, fences and EGL platforms on three engines`.

## Open decisions

Decided 2026-11-29 under the maintainer's standing permission to make
implementation calls for speed: every default below is adopted, with
these additions.

- **1.** The opt-in is scaffolding. Slice 8 deletes the non-kgpu branch,
  `attachKmsCanvas` on kgpu machines, and the option itself; the merged
  batch has no per-machine choice.
- **2.** v1 stays only until slice 8. Slice 8 removes `kandelo.kgpu.v1`,
  its import and `<kandelo/kgpu.h>` from the sysroot in the same world
  rebuild as the switch, so the merged batch serves one kgpu extension.
- **3.** Task 8b records frame pacing and the per-frame relay cost on all
  three engines; a measurable regression against the kernel worker's
  presenter reopens this decision before slice 7.

1. **The per-machine kgpu display opt-in (G1)** sits close to the anti-goal "no compatibility layer, feature flag or fallback". *Default:* keep it as a construction-time device choice, documented as integration-branch scaffolding that slice 8 deletes, like `--stack kgpu`. The alternative is to route every machine's GPU BOs and KMS to kgpu now, which would change the live old stack before the switch.
2. **Keeping `kandelo.kgpu.v1` served beside v2 until slice 8 (G7).** *Default:* keep it. Retiring it now changes the sysroot's `<kandelo/kgpu.h>`, re-keys every package and forces a world rebuild mid-slice. No shipped program imports v1.
3. **ImageBitmap relay instead of transferring the page canvas into the GPU worker (G2).** *Default:* the relay, because the display must survive GPU-worker restart and a failed session's output must be droppable. It costs one `transferToImageBitmap` and two `postMessage` hops per presented frame. Task 8b's spec records frame pacing; revisit only if pacing is measurably worse than the kernel worker's presenter.
4. **`GL_EXT_robustness` instead of `GL_KHR_robustness` (G6).** The design names KHR. *Default:* EXT, the ES 2.0 extension. KHR would add the `GL_CONTEXT_LOST` error on every call after a loss, and its ES 3 entry points, which ES 2.0 programs do not use. KHR can follow with ES 3.0 in iteration 2.
5. **CPU-tier dma-buf EGLImages (G10).** *Default:* `EGL_BAD_MATCH` in slice 5, added in slice 7 only if bring-up shows a target program needs it. It would need a re-upload of the buffer in every submission that lists it.
6. **Pins and driver staging held until GPU completion (G3).** The alternative is a two-stage completion (`Executed` to unpin, `Retired` to signal). *Default:* one stage. The swap throttle bounds what a frame-based program holds, and dEQP's `performance` chunks are the measured check. Revisit if Task 1 or Task 11 shows `GL_OUT_OF_MEMORY` from held staging.
7. **A Wayland resize between a frame's first draw and its swap is dropped (G9).** With direct rendering the frame's front is reserved from its first draw, and unchanged libwayland-egl refuses `wl_egl_window_resize` while a frame is reserved. Mesa applies such a resize to the next frame. *Default:* record it as a boundary in slice 5, with the test that pins the current behavior. Change libwayland-egl to defer a resize that arrives during a frame to `_wpk_wlegl_finish` in slice 7 if bring-up shows a client resizing mid-frame, or else in slice 8 with the switch. Changing it now would change the live old stack's library.
8. **EGLImage-sibling targets are not y-flipped (G9).** This deviates from the 2026-11-30 instruction, which said to render flipped for "another BO-backed (EGLImage-sibling) target". *Default:* flip only window surfaces, as Mesa does, for three reasons:
    - ES 2.0.25 §4.4.3 makes render-to-texture then sampling an identity, which flipped rendering with unflipped sampling would break within one context.
    - wlroots already flips its own projection when it renders into dma-bufs, so flipping again would turn its output upside down.
    - It keeps sampling consistent with Linux, where row 0 of a dma-buf is at t = 0.

    If the maintainer still wants sibling targets flipped, sampling must flip too, and wlroots needs the Linux-observable behavior reconsidered.
