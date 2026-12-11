# Rust GPU driver: iteration 1 design

Status: draft for maintainer review, 2026-11-27. This is a design, not
evidence of implemented or validated behavior.

## Intent

The maintainer wants OpenGL ES 3.0 and WebGPU compatibility, built Rust-first,
on a graphics stack whose authority is owned by Kandelo rather than by the
browser host. Today the browser host carries GL: about 26,000 lines of
TypeScript in `host/src/webgl` decode, validate, track state, rewrite shaders
and emulate OpenGL ES 2.0 over WebGL 2 inside the kernel Worker. Guest C
libraries (`libc/glue/libglesv2_stub.c`, `libegl_stub.c`) encode commands and
keep partial local state. GL runs synchronously inside each ioctl.

Iteration 1 replaces that stack with the architecture Linux uses with Mesa,
on the API Kandelo already supports (GLES2 and EGL 1.5), so that ES 3.0 and
WebGPU can be built on it afterwards:

- a **Rust userspace driver** linked into each GL program, owning GL meaning;
- the **kernel** owning the device, memory, submission, scheduling, fences and
  display;
- a kernel-spawned **GPU worker** that executes low-level command streams
  against the browser's WebGL 2, as a GPU executes command buffers.

The maintainer wants a first iteration soon. The effort is explicitly
**browser-first** (see Constraints).

## Goals

- **Never wait unless the GPU must answer.** Like a Mesa driver, the userspace
  driver models the GPU state it expects. `glGet*`, `glGetError`, validation,
  object state, compile/link status and program reflection are answered in
  process. Only real GPU results wait: pixel readback, `glFinish`, query
  results and fence waits.
- **Rust userspace driver** providing the Khronos `libEGL` and `libGLESv2`
  C APIs for C and Rust programs, replacing the C libraries.
- **GPU worker** owning the WebGL 2 context and the KMS canvas, spawned,
  supervised and stopped by the kernel. GPU work leaves the kernel worker.
- **One graphics memory.** Command streams and payloads live in the graphics
  memory group's shared backing and reach the GPU worker as kernel-issued
  descriptors.
- **Clean start, hard switch.** The new stack is written without reference to
  the existing implementation. When it is ready, it replaces the old stack in
  one switch; the two are never supported side by side.
- **Programs usable** on the new stack: Sway with Foot, ScummVM, Freeciv,
  the SDL2 and modeset demos, and the GLES2/EGL conformance runner.
- **Browsers in this order:** Firefox, then WebKit, then Chromium (Chromium is
  expected to be easiest).

## Non-goals for iteration 1

- OpenGL ES 3.0 (iteration 2). ES3 context requests keep failing with
  `EGL_BAD_MATCH`.
- WebGPU in any form (later iteration; see Open questions).
- Quake. TyrQuake ships only its software renderer; its GL renderer targets
  desktop OpenGL 1.x.
- Programs outside the graphics group. The kernel copy-in path that serves
  them is iteration 1b.
- GL rendering on Node beyond today's embedder-supplied capability (see Node).
- A native (non-JavaScript) host backend; the design keeps room for one.
- Rewriting GBM, `libwayland-egl` or `libdrm`. They stay as they are unless an
  interface with the new EGL requires a change.

## Anti-goals

- **Legacy infection.** Builders must not read or port `host/src/webgl`,
  `libc/glue/libglesv2_stub.c`, `libc/glue/libegl_stub.c`, `gl_abi.h`, or the
  architecture documentation's description of their internals. Permitted
  sources: Khronos specifications (OpenGL ES 2.0.25, GLSL ES 1.00, EGL 1.5 and
  the extensions Kandelo advertises), the WebGL 2 and GLSL ES 3.00
  specifications, Mesa as a design reference, recorded browser-defect
  findings (`docs/browser-support.md`, `tests/runtime-workarounds/`), the
  kernel DRM code being extended, and conformance results.
- **Two models.** No compatibility layer, feature flag or fallback to the old
  stack. The old stack is deleted in the switch.
- **Hidden round trips.** A GL call that the model can answer must not reach
  the GPU worker. Round trips are counted in tests.
- **Blocking executors.** The GPU worker never blocks; the kernel worker never
  waits on the GPU.
- **Guest pointers as physical offsets**, or executor state in group pages.
- **Disguised failure.** An executor-side failure the model did not predict is
  a driver defect or resource exhaustion and is reported as such (diagnostic
  plus context reset); it is never swallowed.

## Constraints

- **Rust-first** (`docs/agent-guidance/host-runtime.md`): policy and semantics
  in Rust; JavaScript executes platform effects. Never instantiate
  `CentralizedKernelWorker` on the main thread.
- **Browser-first, by maintainer decision.** Node keeps protocol parity and
  its current renderer boundary (see Node). The difference is documented in
  `docs/browser-support.md` and `docs/architecture.md`.
- **Memory:** the main thread never owns a VFS `SharedArrayBuffer`; persistent
  browser/audio realms never receive guest memory. The GPU worker is a
  disposable kernel-owned worker. WebKit/JSC charges declared memory ceilings
  at construction (`host/src/runtime-memory-profile.ts`).
- **ABI** (`docs/agent-guidance/abi.md`): the ABI-56 base program surface
  is frozen so that saved programs stay valid
  (`docs/persistent-program-compatibility.md`). The guest reaches kgpu
  through a versioned program extension, `kandelo.kgpu.v1`, following the
  `kandelo.klog.v1` precedent (`docs/program-extensions.md`), not through
  new ioctls. Only programs that import it, the GL programs, carry the new
  requirement; every other program keeps its identity. The kernel–host
  transport bumps `HOST_ADAPTER_VERSION`. The command-stream format and the
  kernel–executor protocol carry their own version constants. No
  compatibility shims.
- **Graphics memory groups** are a preview (`docs/shared-memory-groups.md`):
  members trust each other; plugin-loading programs (dynamic side modules)
  and `vfork` are outside the preview. WebKit is experimental, and repeated
  live desktop replacement can time out there. Because WebKit usability is an
  iteration-1 bar, fixing the group defects WebKit exposes is in scope.
- **Moving programs into the group** (maintainer decision): the standalone
  Freeciv and ScummVM demos, the SDL2 and modeset demos and the conformance
  runner launch with `executionBackend: "memory-group"`. Programs that load
  plugins must use a build without them (for example `scummvm-static`) or
  wait for side-module support in groups.
- **Fork-instrumented packages** link the new library like any other code;
  `scripts/run-wasm-fork-instrument.sh` and the shared-memory instrumenter
  must accept it.

## Approaches considered

**Where the GPU work runs** (maintainer chose B): (A) on the kernel thread
inside the kernel module; (B) in its own module and kernel-spawned worker
from the start; (C) its own module, first on the kernel thread then moved.
B builds the end state once; C only defers the worker work.

**Where the GL state model lives** (maintainer chose i): (i) a Rust
userspace library in each program, as Mesa does, so modeled answers need no
trip at all; (ii) one model inside the GPU worker, which still needs a trip
for answers it already knows. The authority split follows Linux: the kernel
owns the device, memory and execution; the userspace driver owns GL meaning.

**Programs outside the group** (maintainer decision): move the needed
programs into the group now; ship kernel copy-in as iteration 1b.

**Migration** (maintainer decision): clean-room implementation with a hard
switch, rather than porting the TypeScript or running the two side by side.

## Design

### Components and authority

| Component | Owns | Does not own |
| --- | --- | --- |
| Userspace driver (new Rust crate, built as the `libEGL`/`libGLESv2` static libraries) | EGL displays, configs, contexts and surfaces; the full GLES2 state model per context and share group; object names; validation and error state; GLSL ES front end, link rules and reflection; ES2-over-WebGL 2 lowering (formats, cube maps, fixed-point attributes, index types and similar); encoding the low-level command stream; fence and wait requests | Device memory, scheduling, other processes' objects, display state |
| Kernel (`crates/runtime-core`, `crates/kernel`) | DRM device ABI and fds; GPU contexts as kernel objects; GEM/BO handles and lifetimes; DRM master and KMS; dma-fence/syncobj/sync-file; translating submitted ranges into graphics-memory descriptors and pinning them; the submission queue; parking and completing waits; GPU worker spawn, supervision, fault and teardown; process lifecycle cleanup | GL semantics |
| GPU executor (new Rust Wasm module in the GPU worker) | Decoding command streams once into private memory; enforcing per-context object isolation and bounds; mapping driver object names to WebGL 2 objects; issuing backend calls; presentation and KMS scanout composition (gamma, cursor); reporting completions, fence signals, vblank and faults | Any GL-level meaning |
| GPU worker shell (TypeScript) | Worker bootstrap; the WebGL 2 import surface; the transferred canvas; the event loop (`requestAnimationFrame`, timers); doorbell wiring | Decisions about commands |

The executor and userspace driver are both part of the Kandelo product,
versioned with the kernel. The executor is a separate module so GPU execution
runs on its own thread now and can be sandboxed separately later.

### The command stream

- A new, low-level, WebGL 2-shaped command format, defined once in Rust and
  shared by the userspace driver and the executor. It is the "GPU's
  instruction set": it describes backend operations the driver has already
  validated and lowered, not GLES2 calls.
- Object references use driver-chosen names scoped to a kernel GPU context;
  the executor rejects any reference outside the submitting context's share
  group. Cross-process sharing happens only through kernel BOs (dma-buf,
  `EGLImage`).
- Commands carry inline data or descriptors of payload ranges in graphics
  memory.
- The format has its own version constant; a mismatch between driver and
  executor fails loudly at context creation.

### Modeled answers and real waits

- The model is authoritative for errors and state: `glGetError`, `glGet*`,
  `glIs*`, object parameters, framebuffer completeness, compile and link
  status, active attributes and uniforms, and locations are answered in
  process.
- The driver's GLSL ES 1.00 front end decides compile and link results and
  reflection, and emits GLSL ES 3.00 for WebGL 2. If the browser rejects
  translated output the driver accepted, that is a driver defect, surfaced
  loudly through the fault path.
- Real waits: `glReadPixels` and other readback, `glFinish`, query results,
  `eglClientWaitSync` and similar fence waits, and swap throttling. These go
  through kernel fences or readback requests and park only the calling
  thread.
- `GL_OUT_OF_MEMORY` and context loss originating in the browser arrive
  asynchronously; the driver reports them through `GL_KHR_robustness` reset
  status and the next error query, matching how a GPU reset reaches a Mesa
  driver.

### Graphics memory, descriptors and pinning

- The GPU worker receives the graphics group's shared backing
  `WebAssembly.Memory` once; the backing lives as long as the machine. The
  executor module does not import it: Rust cannot address a second memory,
  and multi-memory support is not uniform across engines. Instead the worker
  shell copies each command range named by a descriptor into executor memory
  (the single read the read-once rule requires), and payload descriptors are
  resolved by the backend imports into views over the backing.
- Submissions name virtual ranges. The kernel translates them into scatter
  lists of physical extents (64 KiB pages, possibly discontiguous), pins the
  pages and queues the descriptors. Pins release when the executor retires the
  work.
- Each command is read once into executor memory before it is acted on,
  because group members can change shared memory at any time. Large payloads
  pass from the backing to WebGL 2 through shared views without an
  intermediate copy.
- Iteration 1b adds kernel copy-in to staging pages in the same backing for
  programs outside the group; the executor cannot tell the difference.

### Kernel–executor protocol

- Bounded rings in a kernel-owned shared buffer: submissions and control
  (context, BO, display) from kernel to executor; completions (retirement,
  fence signals, readback done, present and flip done, vblank, faults) back.
- KMS display effects travel in the same ordered ring as GPU work, so a flip
  cannot overtake the rendering it shows.
- The executor wakes on a non-blocking doorbell, drains, calls the backend and
  returns to the event loop, where WebGL updates sync status and presents.
- A full ring parks the submitting thread in the kernel; the kernel never
  blocks.
- Signals, exit and exec during a parked wait follow the kernel's existing
  completion rules; pinned pages stay pinned until retirement.
- Formats are defined once in `crates/shared`.

### Presentation and KMS

- The KMS canvas is transferred to the GPU worker. Scanout of GPU and CPU
  buffers, `2d`/bitmap modes, gamma, cursor composition and `eglSwapBuffers`
  presentation run in the executor; the `requestAnimationFrame`-aligned vblank
  clock runs in the GPU worker and reports through completions.
- The kernel remains the KMS authority: it validates and commits KMS state and
  issues display effects.

### Fences

Kernel dma-fence, syncobj and sync-file objects stay authoritative
(`crates/runtime-core/src/dri/fence.rs`). GPU fences signal from executor
completions. The rule that fences on the shared native context start signaled
does not carry over: a fence is pending until its work retires.

### Backends

The executor calls the platform through a Rust backend interface:

- WebGL 2 over JavaScript imports, in the GPU worker;
- a recording backend for native `cargo test`;
- a null backend, and the embedder-supplied WebGL 2 path, for Node.

The import crossing style (per call or batched) is chosen by measurement in
the first slice. WebGPU and native (wgpu or Dawn) backends come later.

**Crossing decision (slice 1, measured 2026-11-27):** one import per
backend call. Over 10,000 viewport-and-clear pairs, a batched variant (one
`run_batch(ptr, len)` import running a compact call list in JavaScript)
was 0 to 4 ns per call slower on Firefox and Chromium. On WebKit it was 5
to 11 ns faster, against 9 to 10 ns of run-to-run spread. The per-call
medians were about 69 ns on Firefox and Chromium and 195 ns on WebKit,
mostly the JavaScript backend's work and its WebGL 2 calls rather than the
crossing. The batched variant was deleted. Method, engine versions and
every run are in `docs/measurements/2026-11-27-kgpu-crossing.md`. Re-measure
with `apps/browser-demos/test/kgpu-crossing-bench.spec.ts` once commands
that carry more work per call (uploads and draws) exist.

### Node

The kernel, rings, pinning, parking and executor run on Node. Without an
embedder-supplied WebGL 2 context the executor uses the null backend and
`eglInitialize` fails with `EGL_NOT_INITIALIZED`, as today. An
embedder-supplied context keeps working through the WebGL 2 backend in a Node
worker.

### Threads and fork

The driver is thread-safe; contexts are current per thread as EGL requires.
After `fork`, the child inherits the library's memory but not the parent's
kernel GPU contexts; using an inherited context fails as on Linux, and the
child may initialize EGL anew.

## Testing and acceptance

- **Driver unit tests (native, seconds):** the state model, validation,
  errors, GLSL front end and lowering, against the recording backend. Tests
  also count round trips: modeled calls must produce none.
- **Executor and kernel tests (native and Node):** stream decoding,
  isolation, bounds, pinning, parking, cancellation and teardown.
- **Conformance:** dEQP GLES2 and EGL (`scripts/run-graphics-cts.sh`), run
  inside the graphics group, in Firefox, WebKit and Chromium. Results are
  recorded per family; acceptance requires the families the target programs
  use, and all results are reported.
- **Fast regression replays:** recorded command streams from the target
  programs, replayed through the executor with expected images saved from the
  new stack after visual review.
- **Live usability** of Sway+Foot, ScummVM, Freeciv and the SDL2 and modeset
  demos, in Firefox, then WebKit, then Chromium. "Usable" means a person can
  operate each program normally without stalls or visual defects.
- **Measured account** for Sway+Foot against the pre-switch develop: terminal
  open/close, focus latency, CPU and browser memory. Recorded, not a gate.
- `./run.sh test browser-memory` for memory and lifecycle changes.

## Delivery slices

Development happens on an integration branch; the switch lands as one
reviewed series.

1. **Execution foundations:** command-stream format; executor module; GPU
   worker spawn/teardown; rings and doorbell; WebGL 2, recording and null
   backends; kernel GPU contexts, descriptors, pinning, submission and parking.
   A small test program clears and presents a frame. Measure crossing cost.
2. **Userspace driver skeleton:** Rust `libEGL`/`libGLESv2` static libraries
   linked through the SDK into C programs (including fork-instrumented ones);
   EGL on GBM, Wayland and surfaceless; clear and swap.
   *As built (2026-11-28):* one archive, `libkandelo_gl.a`, with EGL on the
   surfaceless platform and pbuffers only. GBM and Wayland moved to slice 5.
   Window swap on them needs a present path and a buffer tier the kgpu
   executor does not have yet, and today `libgbm` and `libwayland-egl` hand
   EGL old-stack buffers, so changing them would change the live old stack.
   See the [slice 2 plan](2026-11-28-rust-gpu-slice2-plan.md).
3. **State model by area,** driven by conformance families: buffers, textures
   and formats, framebuffers, draw state, drawing, queries and errors.
   *As built (2026-11-28):* the whole GLES 2.0 context state, buffers,
   textures and formats, renderbuffers and framebuffers (with
   `GL_OES_rgb8_rgba8`), queries and errors, executed on the GPU worker
   where they need the GPU. Two changes to the plan
   ([slice 3 plan](2026-11-28-rust-gpu-slice3-plan.md), decisions D1-D4):
   - **D1: the dEQP runner moved here from slice 6.** A state model
     "driven by conformance families" needs the families to run on it, so
     a test-support dEQP GLES2 build (`graphics-cts-kgpu`) links
     `libkandelo_gl.a` on a surfaceless/pbuffer platform and runs in a
     memory group in Firefox, WebKit and Chromium
     ([results](../graphics/kgpu-conformance.md)). The demos still move in
     slice 6, and the old-stack runner is unchanged until slice 8.
   - **D2: drawing moved to slice 4.** Draws need linked programs, which
     need the GLSL front end. Slice 3 models vertex-attribute and program
     binding state, so queries and dEQP's per-case reset work, and every
     shader, program, uniform and draw entry point aborts loudly as not
     implemented (D3).

   Slice 4 also owes the buffer twins of Ruling S15: WebGL 2 fixes a
   buffer's type (element or other data) at its first bind (WebGL 2.0
   §5.1), and GLES 2.0 does not, so each GLES buffer gets a WebGL buffer of
   each kind it is used as, created at first use of that kind; the second
   is seeded by `getBufferSubData` in the GPU worker (no guest wait), every
   data call updates all of them, and the element twin is filled through
   `ELEMENT_ARRAY_BUFFER` under an upload vertex array of its own.
4. **GLSL ES 1.00 front end,** link rules, reflection and GLSL ES 3.00 output.
   *As built so far (2026-11-28):* slice 4a, the front end, link rules,
   reflection and the GLES2 shader and program API
   ([slice 4a plan](2026-11-28-rust-gpu-slice4a-plan.md);
   [architecture](../architecture.md), userspace driver). Two decisions
   (rulings E1 and E2 there):
   - **E1: slice 4 splits into 4a and 4b.** The front end is about 11k to
     17k lines on its own (ANGLE, Mesa and glslang component sizes), and
     its compile and link status, logs and reflection can be checked
     natively against dEQP's shader corpus without rendering. So 4a ends
     at the model: every shader and program call answers from it, with no
     kgpu call. 4b covers the GLSL ES 3.00 emitter, executor program
     objects, uniforms, vertex arrays with Ruling S15's buffer twins,
     draws and draw state, and the rendering families.
   - **E2: Kandelo writes its own front end** (`crates/kandelo-glsl`).
     naga's GLSL front end refuses `#version 100` and drops GL uniform
     names and precision; glsl-lang and glsl are parsers only, not
     version-aware for ES 1.00 and need std; glslang is C++, emits no
     GLSL and would add 0.5 to 0.9 MB to every program. glslang serves
     instead as a native differential oracle for compile status.

   Slice 4b owes, besides the scope above:
   - **Uniform state belongs to the executable.** Uniform values,
     sampler units included, live with the executable in use (the linked
     program and its storage), not with the program object, so a failed
     relink keeps "the existing executable and associated state"
     (ES 2.0.25 §2.10.3). Units are 0 after each link until `glUniform1i`.
   - **Sampler-array indexing.** The front end accepts a sampler array
     indexed by the loop index of an unmodified Appendix A §A.4 `for`
     loop, as ES 2.0 requires; GLSL ES 3.00 needs a constant there, so the
     emitter unrolls such loops (or otherwise makes the index constant).
     A loop bound past the array then becomes a constant out-of-range
     index and must be rejected or defined. Arrays of structures holding
     samplers count as sampler arrays today and may be lowered.
   - **Out-of-range dynamic indices** of uniforms, attributes, varyings,
     temporaries, vectors and matrices, which the full language of ruling
     E8 allows, get defined behavior at emission.
   - **Attribute aliasing** is recorded in the reflection and reachable
     with more than 16 active attributes (ruling E12); vertex arrays and the
     emitted shader must act on it.
   - **Precision.** The emitter keeps precision qualifiers, which
     `glGetShaderPrecisionFormat`'s GLSL ES 3.00 minimums rely on.
   - **Shader extensions** such as `GL_OES_standard_derivatives` are 4b
     decisions; 4a exposes none.

   *As built (2026-11-29): slice 4 is done.* Slice 4b
   ([plan](2026-11-28-rust-gpu-slice4b-plan.md), scope rulings F1-F7 in
   its header, F8b-F12 in its ledger) added the GLSL ES 3.00 emitter,
   executor programs, uniforms, vertex arrays with S15's buffer twins,
   draws and the full draw state. dEQP-GLES2 ran on Firefox, WebKit and
   Chromium, every group whole but `performance`, of which 113 of 1,783
   cases were sampled
   ([results](../graphics/kgpu-conformance.md)). How each obligation
   above was met, and where the build departed from the plan:
   - **Uniform state belongs to the executable,** as planned. Each link's
     executable keeps its own values, and a failed relink keeps the old
     executable in use with its values.
   - **Sampler-array indexing (F1)** uses a select chain over the
     constant indices instead of unrolling. An index past the end takes
     the last element. Any other dynamic sampler index stays a compile
     error.
   - **Out-of-range dynamic indices (F2)** are clamped, and stores
     through them are dropped.
   - **Attribute aliasing (F3)** gives one `highp vec4` input per shared
     location.
   - **Precision** is kept on every declaration. Where the IR has none,
     the emitter writes highp, which only raises it.
   - **Shader extensions (F4):** `GL_OES_standard_derivatives` only.
   - **Buffer twins.** S15 holds. Ruling F8b replaced "shadow every
     buffer": the driver copies only element-bound uploads, and reads a
     buffer back once (`BufferRead`) where the CPU must see it.
   - **Draw states WebGL 2 refuses** became emulations instead of
     boundaries:
     - F10 draws differing stencil faces in two passes, a documented
       approximation;
     - F11 emulates a reversed depth range exactly, with a driver vertex
       uniform;
     - F12 folds a constant-color against constant-alpha blend into the
       fragment shader, exact for fixed-point color buffers. F12 replaced
       F5's boundary.

     The two driver uniforms take one vector each, so the driver reports
     255 vertex and 223 fragment uniform vectors.
   - **Primitive restart.** WebGL 2 always restarts at the index type's
     largest value, so the driver widens indices that hold it. An
     element buffer keeps one widened copy, made at its first such draw.
     Client indices are widened and staged per draw.
   - **Deleted attachments.** An attachment keeps a deleted object alive
     (ES 2.0.25 Appendix C.1.3). Slice 3 had made it incomplete.
   - **Executor memory (F9).** Persistent executor memory is accounted
     across contexts against an 8 MiB ceiling.
   - **Point size.** The driver reports `[1, 64]` and the renderer
     clamps only to its own range, so the vertex wrapper clamps
     `gl_PointSize` (found on WebKit in Task 7).
   - **Not met: seamless cube filtering.** It remains a WebGL 2
     boundary.
   - **Not met: `glFinish` completion.** A submission retires when the
     executor has issued it to WebGL, so `glFinish` returns before the GPU
     finishes (ES 2.0.25 §5.1). GPU-bound work can then pile up: dEQP's
     performance cases made Chromium lose its WebGL context. This moves to
     slice 5's fences.
   - **A measured cost.** The WebGL 2 backend reads `getError` after
     every uniform upload and draw, as the isolation guard between kgpu
     contexts. On Chromium that synchronous round trip dominates the
     per-draw cost
     ([measurement](../measurements/2026-11-29-kgpu-draw-crossing.md)).
     Changing it needs its own ruling.

   Slice 7's bring-up should watch for applications that the strict
   invariance and uniform-precision link rules (rulings E10 and E11)
   refuse where native drivers only warn.
5. **Presentation and KMS** in the GPU worker; fences from completions;
   EGL on GBM and Wayland (moved from slice 2).
   *As built (2026-11-30):* the plan is
   `docs/plans/2026-11-29-rust-gpu-slice5-plan.md` (rulings G0–G13); the
   current behavior is `docs/architecture.md` "Kernel GPU execution
   (kgpu)". In three parts that merge together:
   - **5a.** A submission retires when the GPU has finished it: one WebGL
     fence per pump batch, except batches that end in a synchronous
     readback (G3, F13), with the driver's held streams throttled on the
     newest held submission whose retirement brings both limits back
     under (F15). The WebGL 2 backend checks errors once per context run,
     binds null at every context switch and holds a run's readbacks until
     its check passes (G4, F14). The GPU worker never writes guest memory:
     readbacks are transferred buffers `KgpuHost` writes (G5, R21/R22).
     Loss, reset status and kernel-decided restart replay device state to
     a new executor; the driver exposes `GL_EXT_robustness` and
     `EGL_EXT_create_context_robustness` (G6). The guest interface is
     `kandelo.kgpu.v2`, with v1 served beside it until slice 8 (G7).
   - **5b.** kgpu fences, `sync_file` export and EGL fence, wait and
     native-fence syncs (G8). A submission parked on another source's fence
     is interruptible (F18); a hang watchdog resets the device (F17).
   - **5c.** kgpu BOs in the kernel and the executor (G9), with zero on
     fault and EGLImage siblings; KMS display records in the ring, the
     executor's presenter and the page's display sink through the kernel
     worker's relay (G1, G2, G13); EGL window surfaces on GBM and Wayland
     through the unchanged libgbm and libwayland-egl hooks (G11, G12),
     rendered directly and y-flipped into each frame's BO, with submissions
     listing only the BOs their commands touch (F19).

   Deviations from the plan, each accepted by the controller: window
   surfaces render directly into frame BOs instead of private window
   storage (maintainer decision 2026-11-30); EGLImage siblings are not
   flipped (Open decision 8); a caught signal ends a parked kgpu submit
   with `EINTR` and the driver re-issues it, rather than an `SA_RESTART`
   kernel restart; a non-kgpu GBM frame loses the context rather than
   answering `EGL_BAD_ALLOC`; Wayland windows take only alpha-less
   configs; one EGL surface per `wl_egl_window`. The kandelo-cc freshness
   stamp (F16) and the v2 errno list additions wait for slice 8's world
   rebuild. Validation: dEQP-EGL gives 552 Pass, 10 Fail (all boundaries)
   and 1,098 NotSupported on Firefox, WebKit and Chromium. dEQP-GLES2 has
   no new Fail against Slice 4b on any engine. Both are in
   [kgpu conformance](../graphics/kgpu-conformance.md). browser-memory: see
   the architecture's slice 5 notes.
6. **Programs into the group:** demos and conformance runner.
   *As built (2026-12-02):* the plan is
   `docs/plans/2026-12-01-rust-gpu-slice6-plan.md` (rulings H0–H12); the
   current behavior is `docs/architecture.md` "Kernel GPU execution
   (kgpu)". H0 drew the line with slice 7: a moved program links the
   driver through its package, boots grouped on a kgpu display machine,
   creates its EGL display, context and window, presents, takes one
   input it acts on, and retires its GPU worker at a machine switch;
   every defect before the first frame was fixed here, everything after
   it is recorded for slice 7 below.
   - **Linking (H1, H2).** A `kandelo-gl` library package builds the
     driver once and publishes it as `lib/libEGL.a` and `lib/libGLESv2.a`;
     `modeset`, `sdl2-demo`, `freeciv` and `scummvm-static` depend on it
     and link in a private sysroot (`scripts/kandelo-gl-sysroot.sh`),
     with no old-stack variant beside them, and
     `scripts/check-kgpu-gl-imports.py` checks every linked program. The
     SDK sysroot is unchanged (F16 stays in slice 8). Each package
     declares a `shared_memory_from` output that the shell composer
     installs. Outside a group the ordinary output fails `eglInitialize`
     with one diagnostic; a grouped one on a machine that is not a
     display machine fails before its first frame.
   - **Display machines (H3–H6).** The image asks with the `kgpu-display`
     runtime feature, and the app grants it only when it serves the
     executor (`@kandelo-gpu-executor32-wasm`, H5) and enables a memory
     group. The session attaches the display sink to the KMS pane's
     canvas. Every KMS launch on a display machine is grouped and every
     framebuffer launch ordinary (slice review I2 narrowed H6's "every
     display-bound launch"). Every terminal is ordinary, including the
     one a user lands in after the machine's command exits; the command
     and the dock actions start grouped in their own right
     (`startMachineProgram`: a grouped login shell that execs them), and a
     GL program typed in a terminal fails with the driver's one diagnostic
     naming the dock and `kandelo-page-terminal --display=kms` (maintainer
     ruling 2026-12-02, revising H6, after `find` failed with `ENOEXEC` in
     a grouped terminal). Activities do not cross machine
     kinds.
     The four profiles became display machines with no user-facing
     choice (Open decision 5); the ScummVM computer runs
     `scummvm-static` (H7), and its image metadata (`exchange.prefer`)
     with the session's `/run/kandelo/profile` makes a dropped game start
     on that engine.
   - **Pointer geometry.** Input on a display machine maps through the
     mode and the letterbox rectangle Rust publishes in the pane's stats
     (slots 10–15), not the canvas.
   - **Device state (H9).** `KgpuHost` relays the state Rust decides
     (`up`, `restarting`, `down`) to the embedder on both hosts; the KMS
     pane shows a device kept down with a Restart control.
   - **Runner (H8, H10).** `graphics-cts-kgpu` takes the driver from the
     package and declares grouped outputs; the runner launches those with
     `executionBackend: "memory-group"` and fails a launch that is not a
     group participant. dEQP-GLES2 moved from pbuffers to hidden 512x512
     GBM windows (Open decision 4). The `dri-kms-*` suites run against a
     live GPU worker with `KANDELO_TEST_KGPU_DISPLAY=1`.
   - **Driver changes the programs needed:** half-float textures and
     color buffers (`GL_OES_texture_half_float(_linear)`,
     `GL_EXT_color_buffer_half_float`, with `EXT_color_buffer_float` now a
     renderer requirement), `GL_EXT_texture_rg`, and EGLImages of red,
     red-green and half-float GL objects. Stream version 23, GPU worker
     interface 13; `ABI_VERSION` 56, the program digest and
     `HOST_ADAPTER_VERSION` 44 unchanged (H11).
   - **Platform defects found and fixed:** a grouped exec of a large
     program trapped on an infallible allocation while inflating its
     archive member, and its `ENOMEM` surfaced as `EINVAL` (now `ENOMEM`
     both ways); a display machine published its DRM master's release
     only on the next vblank, so a dead client's pid kept the next display
     request waiting (`0173143926`).
   - **Deviations,** each accepted by the controller: the session writes
     `/run/kandelo/profile`, a boot fact for the game importer, and the
     terminal-request format gained `--display=kms` (slice review I3);
     framebuffer launches on a display machine stay ordinary (I2); the
     private-sysroot helper is its own script; sized `R8`/`RG8`
     `glTexImage2D` follows the `EXT_texture_rg` text against dEQP (six
     cases); no display-machine budget gate (Open decision 7).
   - **Validation** (Playwright Firefox 155.0, WebKit 26.6 and Chromium
     153.0.8010.12, canonical products). dEQP-GLES2 on hidden GBM windows
     with slice 5's selection: Pass / Fail / NotSupported 17,601 / 50 / 501
     on Firefox and 17,621 / 29 / 501 on WebKit and Chromium. Against slice
     5, 47 cases moved from NotSupported to Pass (half-float and
     `GL_EXT_texture_rg`), and the only new Fails are the six sized
     `R8`/`RG8` cases below and two Firefox-only projected-mipmap cases of
     the suspected Firefox family. dEQP-EGL: 554 / 10 / 1,044 on each
     engine, the same case for case, the 10 Fails slice 5's boundaries.
     The F13 chunks lost no context. `./run.sh test browser-memory`
     passed (18 of 18 Playwright tests), with the GPU worker retired at
     every Freeciv switch. The smoke (each computer presents, acts on an
     input and retires its GPU worker; a framebuffer Activity on a display
     machine; after the terminal change, the ordinary shell after Freeciv
     quits) passed on each engine, 6 of 6
     ([conformance](../graphics/kgpu-conformance.md),
     [smoke note](../measurements/2026-12-01-kgpu-demos-smoke.md)).
7. **Bring-up** of Sway+Foot, ScummVM, Freeciv, SDL2 and modeset in Firefox,
   then WebKit (including group defects found there), then Chromium.

   *Recorded by slice 6 for this slice* (each with program, engine and
   symptom; [smoke note](../measurements/2026-12-01-kgpu-demos-smoke.md)):
   - **The Freeciv spec aims in mode pixels across the canvas.** On a
     display machine the canvas shows the GPU worker's display-sized frame
     with the mode letterboxed inside it, so `kandelo-freeciv.spec.ts`'s
     clicks and samples land up to 35 CSS pixels off. Retarget the spec
     through `data-kms-geometry` (`kmsModePixelToClient`, about 200
     coordinate sites) and drop its canvas-fit expectation, then re-triage
     the Chromium panel and game-start cases one by one. An aimed Quit
     exits the client on every engine; no client stall remains.
   - **Freeciv's main menu shows vertical shade bands** (Firefox and
     Chromium screenshots), not yet compared with the old stack.
   - **SDL2 on WebKit, `KMS primary scanout stays opaque between shader
     page flips and vblank`:** recorded at slice 6 Task 4 (the translucent
     shader's samples were right, but Escape after typing did not quit
     within 30 s). After the master-slot fix (`0173143926`) it passed on
     WebKit, and again at Task 9 against the canonical products; slice 7
     reopens it if it returns.
   - **Sized `R8`/`RG8` `glTexImage2D`:** six dEQP-GLES2 cases expect a
     sized internal format to be accepted; the driver follows the
     `EXT_texture_rg` text (`GL_INVALID_VALUE`). Check whether dEQP gates
     them on `OES_required_internalformat`.
   - **The desktops:** Freeciv and `scummvm-static` inside Sway and Cage
     cannot draw until those become display machines; their checks are
     `test.fail()` naming this slice, and at slice 6 Task 9 each failed
     because the program never drew. Which driver diagnostic ends them
     was not captured.
   - **A GL program exec'd from an ordinary terminal joins no group.** On
     a display machine every terminal is ordinary; slice 7 is to let an
     exec of a GL program join the machine's group by itself, so a user can
     start one from any terminal.
   - **Open decision 10, for the maintainer:** GL programs outside the
     design's list (LÖVE, part of the browser-memory cycle; `ffplay`; the
     retro emulators; the plugin `scummvm`; `labwc`; `gtk3`;
     `wayland-demo`; Cage) get `kandelo-gl` at slice 8's switch with no
     bring-up, and those that run outside a group lose GL until iteration
     1b. Should slice 7 bring them up, or should slice 8 accept and
     document the loss?
   - Already carried: the E10/E11 link-rule refusals, CPU-tier dma-buf
     EGLImages, the dropped mid-frame Wayland resize, FBO flips sharing a
     run with a pre-flushed stream, alpha configs on Wayland windows, and
     the regression replays (Open decision 9).
8. **Switch:** delete `host/src/webgl`, the synchronous `host_gl_*` imports
   and the C GL/EGL libraries; bump versions; update `docs/architecture.md`,
   `docs/browser-support.md`, `docs/graphics/compatibility-v1.md` and
   `docs/future-improvements.md`.

   *As built (2026-12-07):* the plan is
   `docs/plans/2026-12-06-rust-gpu-slice8-plan.md` (scope decisions K0–K11,
   maintainer decisions M1–M9); the current behavior is
   `docs/architecture.md` "Kernel GPU execution (kgpu)" and
   "Linux-compatible graphics devices". The Rust driver is now the only GL.
   - **K0, the census.** `scripts/check-gl-switch-census.sh` searches the
     tree for every name of the deleted stack and passes only on its
     allowed records: the frozen ABI records, `docs/abi-versioning.md`
     history, dated measurements, retired runtime-workaround entries, the
     frozen fixture's provenance, and the code that refuses old names.
   - **K1, versions.** `ABI_VERSION` stays 56 and the program digest did
     not move. `HOST_ADAPTER_VERSION` went 49 to 50: the kernel lost every
     `host_gl_*` import, `host_gbm_gpu_bo_create`, the old presenter's
     `host_kms_addfb`, `host_kms_set_fb`, `host_kms_set_gamma` and
     `host_kms_rmfb`, the host cursor transport, the host GL fence export,
     `host_gbm_bo_bind`, and the four `host_gbm_bo_*` registry imports.
     Request 604 (the first kgpu interface) answers `ENOSYS` and is never
     reused; 605 and 606 are unchanged. The stream, protocol, GPU worker
     interface and replay formats did not change.
   - **K2, frozen records.** The old GL ioctl declarations keep emitting
     the same snapshot sections. Everything that executed them is gone.
     The kernel answers the 17 old requests with `ENODEV` and one kernel
     log line per process (`dri::old_gl`), and
     `frozen_old_stack_program_fails_cleanly` runs a program built before
     the switch, ordinary and grouped.
   - **K3, every machine is a kgpu display machine.** The `kgpu-display`
     feature, the GL scanout feature, the embedders' display opt-ins, the
     machine-kind refusals and the SCUMM-drop boundary are gone. Image
     validation refuses the two retired features by name (M9) and
     requires `executionBackend: "memory-group"` for `kms`. A deployment
     without the GPU executor boots machines without a GPU (the device
     goes down at the first kick, flips complete on timer vblanks, GL
     answers `ENODEV`), and a `kms` profile there fails at boot with a
     named message. Every Activity starts on every machine, and a SCUMM
     game dropped anywhere starts grouped.
   - **No ordinary graphics memory.** Beyond the plan (controller rulings
     2 and 3), ordinary processes lost KMS dumb buffers and every BO
     mapping (`refuse_ordinary_dumb`), and the host lost its BO registry,
     its ordinary-mapping coherence engine and the imports that fed them:
     the host now keeps no BO record. A census first showed that no
     shipped launch did KMS as an ordinary process.
   - **K4 and K5, programs and tests.** Link-only programs relink through
     the sysroot. Tests whose subject was the old stack were deleted;
     DRI, KMS and GBM tests run grouped on display machines. The old
     dEQP builds were deleted and the kgpu build renamed `graphics-cts`,
     and the runner lost `--stack` and its Node host. `wlcompositor` was
     ported from the stubs' private EGL calls to standard dma-buf
     EGLImages. Twelve runtime-workaround entries were retired.
   - **K6, the v2 batch.** `kgpu_v2::ERRORS` lists 17 errnos, each traced
     to a kernel source. `KGPU_SUBMIT_NONBLOCK` is implemented in the
     kernel and hosts, with Rust deciding that its `EAGAIN` is final;
     the driver does not set it yet. `<kandelo/kgpu_v2.h>` is generated
     into the musl overlay, and v2 is in the link allowance. v2 is frozen
     once this branch merges.
   - **K7 and K8, the sysroot.** `scripts/build-musl.sh` builds the driver
     into the core wasm32 sysroot, `--core-only` included, as `libEGL.a`
     and `libGLESv2.a` with `egl.pc` and `glesv2.pc`; `sysroot64` has no
     GL archive. The core sysroot's key folds in the driver's Cargo
     closure key, package keys take `cargo:kandelo-gl` and
     `cargo:kandelo-cc`, and kandelo-cc's freshness stamp is its closure
     key, checked per run through a content witness (F16). The
     `kandelo-gl` package, its private-sysroot helper, the C stubs and
     `gl_abi.h` were deleted, the last three unopened.
   - **K9 and K10, validation (maintainer ruling 2026-12-07).** The
     branch ran no world rebuild: the maintainer runs it on develop after
     the merge. The branch's gate was one graphics partial rebuild with
     Chromium's kgpu demos, desktops, SNKRX, SDL2 and the grouped smokes,
     one desktop check each on Firefox and WebKit, the native, ABI and
     host GPU tests and browser-memory. The PR records what ran.
   - **K11, landing.** The branch lands as a curated chain of commits
     built with git plumbing, whose last tree equals the validated tree.

   Deviations, each accepted by the controller:
   - `MODE_CREATE_DUMB` keeps its display-attached condition. Production
     kernels always have a display, so behavior is the same, and removing
     it would have meant converting about 100 native KMS tests that run
     without one.
   - `refuse_old_gl` takes the host (for the log line), not the request.
   - `tests/graphics/libc/` lost only its stub-interface sources and
     their runners: 27 runners there test live glue.
   - Of the old `egl_*` programs, three were deleted and
     `egl_image_ownership` moved to kgpu.
   - labwc's source was kept and excluded from the supported set instead
     of deleted (M4).
   - `scripts/build-programs.sh` dropped its header-based GL auto-append
     instead of keeping it for other programs.
   - The CTS plan and summary JSON went to version 2 without `stack`.
   - The frozen pre-switch program is committed through a narrow
     `.gitignore` negation.

   Follow-ups this slice records and does not do (most in
   [future improvements](../future-improvements.md#graphics)):
   - wrong-window input after Firefox releases pointer lock (SFWBar);
   - the general benchmark suites against develop;
   - a dEQP rerun on the final stack, and the full conformance suites;
   - the WebKit dock delay (about 1.05 s of Worker start);
   - the WebKit Service Worker soak (F3);
   - GL typed into an ordinary terminal (M3);
   - labwc's revival (M4);
   - the driver's use of `KGPU_SUBMIT_NONBLOCK`;
   - the inert `DestroyBo` release effect;
   - the closure walker following dev-dependencies, so `gpu-executor` and
     `fork-instrument` edits re-key every SDK package;
   - grouped launches for the 21 `wlcompositor`-family smokes and
     `kandelo-wayland.spec.ts`;
   - per-Worker memory (about 33 MiB on Chromium) and the cost of one
     Worker per process;
   - four platform-performance explorations: the grouped syscall round
     trip, libc's stdio read buffer, the grouped translator's CPU cost,
     and browser memory;
   - carried: the libwayland-egl resize deferral and ARGB fronts, `/dev/dsp`
     sharing (F7), the guest defects in F2, storing already-compressed
     media uncompressed in game archives, and grouped ports of the
     ordinary exact-mapping test scenarios.

## Risks

- **GLSL ES front end** is the largest single component; an existing Rust
  parser crate may help, but ES 1.00 semantics and link rules are the work.
- **Library size** in every GL program; measure, and consider sharing later.
- **Rust static library in C programs**: allocator, panic handling and
  duplicate standard-library copies when the program is itself Rust.
- **Worker platform differences:** `requestAnimationFrame` and
  `OffscreenCanvas` in dedicated workers and `Atomics.waitAsync` vary by
  engine; verify in slice 1.
- **WebKit group defects** now block the WebKit bar.
- **Recorded browser defects** that the old stack worked around must be
  re-addressed from the defect records, not from its code.

## Left to the builder

Crate and module names; command and ring encodings; doorbell mechanism;
backend crossing style (by measurement); the order of areas within slice 3;
which GLSL parsing crate, if any.

## Open questions

- WebGPU: should guest programs use WebGPU directly, should WebGPU be an
  executor backend under GL, or both? Decides the WebGPU iteration's shape.

## Later iterations

- **1b:** kernel copy-in for programs outside the group.
- **2, ES 3.0:** extend the userspace driver to ES3 contexts and GLSL ES
  3.00. The recovered 2026-11-01 expansion plan's list of ES 3.0 differences
  from WebGL 2 is a specification-level input. Mapped buffers can map
  graphics-memory pages directly. dEQP-GLES3 packaging can start any time.
- **WebGPU,** per the open question.
- **Native backend** for non-JavaScript hosts.

## References

- `docs/shared-memory-groups.md`
- `docs/graphics/cts-coverage-v1.md`, `docs/graphics/conformance-testing.md`
- `docs/future-improvements.md` ("Implement OpenGL ES 3.0 contexts")
- Recovered 2026-11-01 expansion plan and the 2026-11-09 campaign plan, kept in
  this worktree's `.context/gles3-webgpu/`
- mho22's `wgpu-window` package and Rust standard library work: commit
  `145f37cde2`
