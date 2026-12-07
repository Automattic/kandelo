# Rust GPU slice 3: GLES2 state model by area — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `kandelo-gl` models the whole GLES 2.0 context state and the buffer, texture, renderbuffer and framebuffer objects, executes what those need on the GPU worker, and runs the real dEQP GLES2 runner on itself. The state, buffer, texture and framebuffer families that need no shaders must pass in Firefox, WebKit and Chromium.

**Architecture:** The driver keeps answering every query in process. New `kgpu-stream` ops carry validated, lowered effects: state that changes rendering, object creation, uploads from graphics memory, and attachments. The executor maps driver-chosen object names to WebGL 2 objects per context. A test-support build of the dEQP package links `libkandelo_gl.a` through a new surfaceless/pbuffer dEQP platform and runs inside a memory group.

**Tech stack:** Rust no_std (`crates/kandelo-gl`), `crates/kgpu-stream`, `crates/gpu-executor`, `host/src/kgpu` (WebGL 2), VK-GL-CTS dEQP GLES2 (`packages/registry/graphics-cts`), `scripts/run-graphics-cts.sh`, Playwright.

**Spec:** `docs/plans/2026-11-27-rust-gpu-driver-design.md`. Authority for GL behavior: OpenGL ES 2.0.25 (state tables 6.2–6.30, §2–§4) and EGL 1.5. Slice 2's plan and ledger (`docs/plans/2026-11-28-rust-gpu-slice2-plan.md`, `.superpowers/sdd/2026-11-28-rust-gpu-slice2-plan/progress.md`, rulings S1–S8) describe the driver as it stands.

**Scope decisions (controller, under the maintainer's speed authorization, 2026-11-28):**

- **D1. The conformance runner comes onto the new stack now, not in slice 6.** The design calls slice 3 "driven by conformance families", which is impossible while dEQP runs only on the old stack. This slice adds a test-support dEQP build on `kandelo-gl` that runs in a memory group, in browsers. The demos still move in slice 6. The old-stack `graphics-cts` package is unchanged until slice 8, which retires it or makes the new build its only build.
- **D2. Drawing moves to slice 4.** Draw calls need linked programs, and those need the GLSL front end (slice 4). This slice models vertex-attribute and program binding state, so `glGet*` and dEQP's per-case state reset work, but it executes no draws. `glUseProgram` with a nonzero name, and every shader/program call, stays not implemented here.
- **D3. Every GLES2 and EGL 1.4 entry point is defined (revises ruling S4).** dEQP links GLES2 directly: 141 functions, plus the 34-function EGL 1.4 table. So each one must exist. Calling a function whose model is not implemented yet writes `kandelo-gl: <function> not implemented` and aborts the process. dEQP's runner records that as a crash for the case and moves on. An implemented function receiving a valid enum its model does not cover yet still aborts the same way (S4).
- **D4. Browser-first for conformance.** Node has no WebGL 2 without an embedder's context. dEQP runs in Playwright browsers, with Firefox during development. All three engines run at the end of the slice. Native `cargo test` covers the model.

## Global constraints

- **Clean room.** Never read or port `host/src/webgl/**`, `libc/glue/libglesv2_stub.c`, `libc/glue/libegl_stub.c`, `libc/glue/gl_abi.h`, or the architecture doc's description of their internals. Permitted sources: the Khronos ES 2.0.25, EGL 1.5 and WebGL 2 specifications; the headers in `libc/musl-overlay/include/{EGL,GLES2,KHR}`; the dEQP sources, as tests to pass rather than implementations; and Mesa as a design reference.
- **Never wait unless the GPU must answer.** Every `glGet*`, `glIs*`, `glGet*Parameter*`, `glCheckFramebufferStatus` and `glGetError` is answered from the model with no kgpu call. Only these may wait:
  - `glReadPixels`;
  - `glFinish`;
  - the `eglInitialize` device probe.

  Pin this in each task's tests with `FakeDevice::calls()`.
- **The model is authoritative.** The executor never decides GL errors. If WebGL 2 rejects something the driver accepted, that is a driver defect. The executor faults the context, as it does today, and the driver reports `EGL_CONTEXT_LOST` plus one diagnostic (S8).
- **Read once, payloads by extent.** Upload data is passed through the submit buffer table, `KGPU_ACCESS_READ`, naming guest memory, and copied or viewed by the executor exactly as slice 1's rules require. The driver applies `GL_UNPACK_ALIGNMENT` and `GL_PACK_ALIGNMENT` itself and hands the executor tightly specified rows. Client-memory reads the GPU must see later, such as buffer data, are copied at the call: the driver either submits before returning, with the buffer pinned until it retires, or stages a copy in its own heap. Implementers decide per call. The application may free or reuse its pointer as soon as the GL call returns.
- **Object names are driver-chosen and per context.** No share groups yet (S5). Executor objects live in the submitting context and die with it.
- **Stream versioning.** Each task that adds ops bumps `KGPU_STREAM_VERSION` by one and updates `programs/kgpu-clear.c` and every other stream producer (Task 1 of slice 2 lists them). The base ABI-56 program digest must not change (`scripts/check-abi-version.sh`).
- **Repository rules.**
  - Use `scripts/dev-shell.sh` for every build and test. Run one vitest or Playwright run at a time.
  - Never use `git stash`, `git reset --hard` or `git checkout -- <path>`. Stage explicit paths.
  - Commit titles use `Area: Purpose`, and commit bodies wrap at 72 columns.
  - Host triple: `aarch64-apple-darwin`.
  - No world builds, `prepare-browser`, `setup --all` or the whole host suite.
  - Disk is tight: stop and report if free space falls below 5 GiB.

## Review focus

1. **The application frees or overwrites its upload buffer right after the call.** `glBufferData`, `glTexImage2D` and `glTexSubImage2D` must produce the data as it was at the call. Pinned in Tasks 4 and 5: overwrite the client memory after the call, then read back or query.
2. **Unpack and pack alignment and row padding.** `GL_UNPACK_ALIGNMENT` 1/2/4/8 with odd widths, and RGB and LUMINANCE rows. `glReadPixels` with `GL_PACK_ALIGNMENT` 1 and 8 and odd widths. Pinned in Tasks 5 and 6.
3. **Deleting an object while it is bound or attached.** ES 2.0 §2.9, §3.7.12 and §4.4.4:
   - deleting a bound object unbinds it from the current context;
   - deleting an attached renderbuffer or texture detaches it only from the currently bound framebuffer;
   - framebuffer completeness changes accordingly.

   Pinned in Task 6.
4. **Limits.** `GL_MAX_TEXTURE_SIZE`, `GL_MAX_CUBE_MAP_TEXTURE_SIZE`, `GL_MAX_RENDERBUFFER_SIZE` and `GL_MAX_VIEWPORT_DIMS` must be values every one of the three engines' WebGL 2 supports. Inputs above them give `GL_INVALID_VALUE`, never an executor fault. Pinned in Task 2 (fixed values) and Tasks 5–6 (inputs).
5. **dEQP's per-case state reset** (`glu::resetState`) must succeed with no GL error, or every case fails. Pinned in Task 3: dEQP's `prerequisite` and `info` families pass.

---

### Task 1: Every GLES2 and EGL 1.4 entry point exists

**Files:**
- Create: `crates/kandelo-gl/src/gles/stubs.rs`
- Modify:
  - `crates/kandelo-gl/src/gles/entry.rs`
  - `crates/kandelo-gl/src/egl/entry.rs` and `egl/surface.rs`
  - `crates/kandelo-gl/build-archive.sh`: its defined-symbol check covers the full list.
- Test: `crates/kandelo-gl/src/gles/tests.rs`, `crates/kandelo-gl/src/egl/tests.rs`

**Interfaces:**
- Produces: every function declared in `libc/musl-overlay/include/GLES2/gl2.h` (GL_ES_VERSION_2_0, 142 functions including `glReleaseShaderCompiler`) and every EGL 1.4 function in `EGL/egl.h`, exported with the header's signature.
- Unmodeled GLES2 functions call `sys::not_implemented("<name>")` after releasing the lock (S7). These are the shader, program, uniform, attribute-location, vertex-array and draw functions, plus any area a later task has not reached.
- EGL 1.4 functions get real, truthful answers now, because the surfaceless platform has no windows or pixmaps:
  - `eglCreateWindowSurface` → `EGL_BAD_MATCH`, since no config has `EGL_WINDOW_BIT` (§3.5.1).
  - `eglCreatePixmapSurface` → `EGL_BAD_MATCH`.
  - `eglCreatePbufferFromClientBuffer` → `EGL_BAD_PARAMETER` (no client-buffer types).
  - `eglBindTexImage` and `eglReleaseTexImage` → `EGL_BAD_MATCH` (§3.6.1, `EGL_TEXTURE_FORMAT` is `EGL_NO_TEXTURE`).
  - `eglCopyBuffers` → `EGL_BAD_NATIVE_PIXMAP`.
  - `eglSurfaceAttrib`: `EGL_SWAP_BEHAVIOR`, `EGL_MIPMAP_LEVEL` and `EGL_MULTISAMPLE_RESOLVE` per §3.5.6. Values the config cannot support → `EGL_BAD_MATCH`.
  - `eglWaitGL`: as `eglWaitClient` with the ES API.
  - `eglWaitNative`: `EGL_TRUE` (no native engine).
- `eglGetProcAddress` resolves every exported name.

- [ ] **Step 1: Write failing tests.**
  - `every_gl2_header_function_is_exported`: parse `gl2.h` like `tokens_match_the_gles2_header` does, and compare against the `procs!` table and the archive's `llvm-nm` list inside `build-archive.sh`.
  - `every_egl14_function_is_exported`.
  - One test per EGL 1.4 function above, with its exact error.
  - `unmodeled_gl_function_aborts_after_unlock`.
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.** Generate the stubs from a list in code. The header test keeps the list exact.
- [ ] **Step 4: Run** `cargo test -p kandelo-gl` and `build-archive.sh` (PASS). Run `cd host && npx vitest run test/kgpu-gl-link.test.ts` (PASS).
- [ ] **Step 5: Commit** `GPU: Define every GLES2 and EGL 1.4 entry point in kandelo-gl`.

### Task 2: The whole GLES2 context state, with depth and stencil surfaces

**Files:**
- Modify:
  - `crates/kandelo-gl/src/gles/{state.rs,mod.rs,entry.rs}`
  - `crates/kandelo-gl/src/egl/config.rs`
  - `crates/kgpu-stream/src/lib.rs`
  - `crates/gpu-executor/src/{lib.rs,backend.rs}`
  - `host/src/kgpu/webgl2-backend.ts` and the R7 WebGL 2 test double
  - the stream producers
- Test: `gles/tests.rs`, executor tests, `host/test/kgpu-host.test.ts`

**Interfaces:**
- Produces: the model for ES 2.0.25 state tables 6.2–6.30, except object contents (buffers, textures, renderbuffers, framebuffers, shaders and programs). That covers:
  - every capability (`glEnable`, `glDisable`, `glIsEnabled`);
  - blend, depth, stencil, cull, front face, polygon offset, scissor, viewport and depth range;
  - color, depth and stencil write masks; clear color, depth and stencil; line width; hints; sample coverage;
  - pixel store (`GL_PACK_ALIGNMENT`, `GL_UNPACK_ALIGNMENT`); active texture unit;
  - the binding points (`GL_ARRAY_BUFFER_BINDING`, `GL_ELEMENT_ARRAY_BUFFER_BINDING`, `GL_TEXTURE_BINDING_2D`/`CUBE_MAP` per unit, `GL_FRAMEBUFFER_BINDING`, `GL_RENDERBUFFER_BINDING`, `GL_CURRENT_PROGRAM`), held as names and bound by later tasks;
  - per-attribute vertex state (enable, size, type, normalized, stride, pointer, buffer binding, current value: `glVertexAttrib*`, `glGetVertexAttrib*`, `glGetVertexAttribPointerv`);
  - all implementation-dependent values (table 6.18 and 6.19).

  `glGet*` covers every pname in those tables with §6.1.2 conversions.

  This task implements `glBindBuffer`, `glBindTexture`, `glBindFramebuffer` and `glBindRenderbuffer` as name binding, including the ES 2.0 rule that binding an unused name creates it. Tasks 4–6 give the named objects their contents and add the gen, delete and is entry points. dEQP's per-case reset binds name 0 to every point, so these must work here.

  `glVertexAttribPointer` with buffer 0 and any pointer, and `glDisableVertexAttribArray`/`glEnableVertexAttribArray`, are implemented as state. `glUseProgram(0)` is valid; a nonzero name → `GL_INVALID_VALUE` (no programs exist yet).
- Produces, as fixed implementation values:
  - `GL_MAX_TEXTURE_SIZE = 4096`, `GL_MAX_CUBE_MAP_TEXTURE_SIZE = 4096`, `GL_MAX_RENDERBUFFER_SIZE = 4096`, `GL_MAX_VIEWPORT_DIMS = 4096,4096`;
  - `GL_MAX_VERTEX_ATTRIBS = 16`;
  - `GL_MAX_TEXTURE_IMAGE_UNITS = 16`, `GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS = 16`, `GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS = 32`;
  - `GL_MAX_VERTEX_UNIFORM_VECTORS = 256`, `GL_MAX_FRAGMENT_UNIFORM_VECTORS = 224`, `GL_MAX_VARYING_VECTORS = 15`;
  - `GL_ALIASED_POINT_SIZE_RANGE = 1,1024`, `GL_ALIASED_LINE_WIDTH_RANGE = 1,1`;
  - `GL_SUBPIXEL_BITS = 4`, `GL_SAMPLE_BUFFERS = 0`, `GL_SAMPLES = 0`;
  - `GL_NUM_COMPRESSED_TEXTURE_FORMATS = 0`, `GL_NUM_SHADER_BINARY_FORMATS = 0`;
  - `GL_SHADER_COMPILER = GL_TRUE`.

  Each is at or below what WebGL 2 guarantees on all three engines (WebGL 2 spec §"Required limits"). The executor checks each at context create against the real `getParameter` values and faults the context with `ENOTSUP` if the browser cannot meet one. The driver reports that as context creation failure plus a diagnostic.
- Produces: EGL configs extended to three, all RGBA8888 pbuffer ES2 conformant: depth/stencil 0/0 (ID 1), 24/0 (ID 2) and 24/8 (ID 3). Pbuffer surfaces carry depth and stencil renderbuffers to match. `SurfaceCreate` gains `depth_bits: u8, stencil_bits: u8`.
- Produces, as new stream ops:
  - `SetState`: one op carrying a compact tagged state block for the rasterization state WebGL needs at clear time: scissor box and enable, color, depth and stencil masks, dither, and clear depth and stencil. The implementer defines the block layout. The driver encodes only changed values (redundancy elimination as in slice 2).
  - `Clear` unchanged: masks now include depth and stencil.

  State that affects only draws (blend, depth func, cull and so on) is modeled and queryable but not encoded until slice 4 needs it. Record this in the code.

- [ ] **Step 1: Write failing tests.**
  - `every_state_table_pname_is_queryable` (table-driven from a list transcribed from 6.2–6.30 with initial values).
  - `initial_values_match_tables`.
  - `enable_disable_isenabled_all_caps`.
  - `invalid_enums_and_values` per setter: for example `glBlendFunc` bad factor → `INVALID_ENUM`, negative `glLineWidth` → `INVALID_VALUE`, and `glStencilFuncSeparate` bad face → `INVALID_ENUM`.
  - `vertex_attrib_state_round_trip`.
  - `scissored_masked_clear_encodes_state` (decoded stream shows `SetState` before `Clear`).
  - `depth_stencil_configs_choose`.
  - `queries_make_no_device_calls`.
  - Executor tests: `scissor_limits_clear` and `depth_clear_reads_back_via_stencil_free_path`. Use the recording backend; the WebGL test double models scissor and masks.
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.** Bump the stream version and update the producers.
- [ ] **Step 4: Run** native tests, executor tests, `cd host && npx vitest run test/kgpu-*.test.ts`, and the slice-2 browser spec `kgpu-egl-clear.spec.ts --project=firefox` (PASS).
- [ ] **Step 5: Commit** `GPU: Model the whole GLES2 context state`.

### Task 3: dEQP GLES2 on kandelo-gl in a memory group

**Files:**
- Create:
  - `packages/registry/graphics-cts-kgpu/`: a test-support package sharing `graphics-cts`'s pinned source, patches and `prepare-source.py`. It has its own `package.toml`, `build.toml` and build script. Its build inputs name `crates/kandelo-gl/**`, `crates/kgpu-stream/**` and `crates/kandelo-gl/build-archive.sh`, so its cache key follows the driver. Its outputs are `deqp-gles2.wasm` and `deqp-data.zip`; the EGL module isn't needed yet.
    - Its CMake replaces the platform with a new `src/tcuKandeloSurfacelessPlatform.cpp`:
      - an EGL display through `eglGetPlatformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, NULL)`;
      - no window or pixmap factory;
      - the static EGL 1.4 table plus `eglGetProcAddress`, as `tcuKandeloPlatform.cpp` does today, read only for its public structure.
    - It links `libkandelo_gl.a` in place of `EGL` and `GLESv2`, and drops `gbm` and `drm`.
    - It must not use `de::DynamicLibrary`.
  - `docs/graphics/kgpu-conformance.md`: per family, the case counts, results per engine, the run date, the commit and the exact command.
- Modify:
  - `scripts/run-graphics-cts.sh`, `tests/graphics/cts-run.mjs` and `apps/browser-demos/test/graphics-cts-suite.run.ts`: a `--stack kgpu` option. It:
    - selects the new package's binary;
    - converts it with `sdk/bin/wasm32posix-shared-memory`;
    - boots `BrowserKernel` with `experimentalMemoryGroup` (a `maximumPages` that fits dEQP's 16384-page maximum) and `gpuExecutorUrl`;
    - spawns with `executionBackend: "memory-group"`;
    - passes `--deqp-surface-type=pbuffer --deqp-gl-config-name=rgba8888d24s8ms0`.

    This is the template from `kgpu-egl-clear.spec.ts`. The old-stack path is unchanged.

**Interfaces:**
- Consumes: Tasks 1–2, plus `kgpu-egl-clear.spec.ts`'s boot sequence.
- Produces: the command `scripts/run-graphics-cts.sh gles2 firefox <selector> --stack kgpu`, which later tasks use as acceptance.

- [ ] **Step 1: Write the failing acceptance.** Build the package (`./run.sh partial <image> graphics-cts-kgpu` or the package build path the README names; announce the image). Then run `scripts/run-graphics-cts.sh gles2 firefox info --stack kgpu` and `... functional.prerequisite --stack kgpu`. Expected: fail, because the tooling does not exist yet.
- [ ] **Step 2: Implement** the package, the platform and the runner option. If a C++ link reports `compiler_builtins`/compiler-rt duplicates, fix it in `build-archive.sh` flags (Task 2 of slice 2 found none in C). If nothing fixes it, stop and report.
- [ ] **Step 3: Run** `info` (6 cases), `functional.prerequisite` (3) and `functional.implementation_limits` (16) on Firefox. Expected: all Pass, or NotSupported with dEQP's stated reason. Fix failures at their owning layer: driver model, executor or platform. Do not edit dEQP test logic.
- [ ] **Step 4: Record** results in `docs/graphics/kgpu-conformance.md`.
- [ ] **Step 5: Commit** `GPU: Run dEQP GLES2 on kandelo-gl in a memory group`.

### Task 4: Buffer objects

**Files:**
- Modify: `crates/kandelo-gl/src/gles/` (a new `buffer.rs`), `kgpu-stream`, executor, `webgl2-backend.ts` and its double.
- Test: native tests, executor tests, dEQP.

**Interfaces:**
- Produces:
  - `glGenBuffers`, `glDeleteBuffers`, `glBindBuffer`, `glIsBuffer`;
  - `glBufferData` and `glBufferSubData` with `GL_STREAM_DRAW`, `GL_STATIC_DRAW` and `GL_DYNAMIC_DRAW`;
  - `glGetBufferParameteriv` (`GL_BUFFER_SIZE`, `GL_BUFFER_USAGE`).

  Errors follow §2.9: bad target or usage → `INVALID_ENUM`; negative size or offset → `INVALID_VALUE`; no buffer bound → `INVALID_OPERATION`; `offset + size > BUFFER_SIZE` → `INVALID_VALUE`. Deleting a bound buffer unbinds it, including from vertex-attribute bindings in the current context.
- Produces, as stream ops: `BufferCreate {name}`, `BufferDestroy {name}`, `BufferData {name, target_hint, size, usage, src: buffer index or none}`, `BufferSubData {name, offset, size, src}`. The executor checks that `src` names a READ buffer of at least `size` bytes. A size of 0 with no data allocates zero-filled storage.

- [ ] **Step 1: Write failing tests.**
  - `buffer_lifecycle_and_queries`
  - `buffer_errors_per_section_2_9`
  - `delete_bound_buffer_unbinds_everywhere_in_context`
  - `client_memory_overwritten_after_call_is_not_seen`: read back through a recording backend's buffer contents.
  - `queries_make_no_device_calls`
  - Executor: `buffer_data_reads_src_once` and `buffer_sub_data_out_of_range_faults`.
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** native and executor tests, then dEQP on Firefox: `functional.state_query.buffer_object` and `functional.negative_api.buffer`. In the latter, only the buffer cases must pass; framebuffer and renderbuffer cases wait for Task 6 and may abort. Record the results.
- [ ] **Step 5: Commit** `GPU: Model GLES2 buffer objects`.

### Task 5: Textures and formats

**Files:**
- Modify: `crates/kandelo-gl/src/gles/` (a new `texture.rs` and `format.rs`), `kgpu-stream`, executor, `webgl2-backend.ts` and its double.
- Test: native tests, executor tests, dEQP.

**Interfaces:**
- Produces:
  - `glGenTextures`, `glDeleteTextures`, `glBindTexture`, `glIsTexture`, `glActiveTexture` (already modeled);
  - `glTexImage2D`, `glTexSubImage2D`, `glCopyTexImage2D`, `glCopyTexSubImage2D`;
  - `glCompressedTexImage2D` and `glCompressedTexSubImage2D` (no formats, so always `INVALID_ENUM` per §3.7.3);
  - `glTexParameter{i,f}{,v}`, `glGetTexParameter{i,f}v`, `glGenerateMipmap`;
  - `glPixelStorei` (already modeled).
  - Per-level model: width, height, format, type, and cube-face completeness. That covers texture completeness (§3.7.10), cube-map completeness, and NPOT rules (§3.8.2: NPOT textures with mipmap filters or a non-`CLAMP_TO_EDGE` wrap are incomplete; not queryable but needed in slice 4).
- Errors per §3.7.1–3.7.12: format/internalformat mismatch, invalid type/format pairs, level and size limits, border not 0, non-square cube faces, `glGenerateMipmap` on NPOT or incomplete cube → `INVALID_OPERATION`, and so on.
- Lowering, done by the driver, is Rust policy:
  - ES2 unsized `GL_ALPHA`, `GL_LUMINANCE`, `GL_LUMINANCE_ALPHA`, `GL_RGB` and `GL_RGBA` with `UNSIGNED_BYTE`, `UNSIGNED_SHORT_5_6_5`, `UNSIGNED_SHORT_4_4_4_4` and `UNSIGNED_SHORT_5_5_5_1` map to WebGL 2's matching unsized formats, which WebGL 2 still accepts.
  - The driver repacks rows to tight packing (alignment 1) before upload. The executor always uploads with `UNPACK_ALIGNMENT = 1`.
  - `glCopyTexImage2D` from the bound read framebuffer goes as a stream op.
- Produces, as stream ops: `TextureCreate`, `TextureDestroy`, `TextureImage {name, target(face), level, internalformat, w, h, format, type, src}` (a missing `src` means uninitialized storage), `TextureSubImage`, `TextureCopy`, `TextureCopySub`, `TextureParam` (only parameters WebGL needs) and `GenerateMipmap`.

- [ ] **Step 1: Write failing tests.**
  - `tex_image_errors_per_3_7`
  - `unpack_alignment_repacks_rows` (alignment 1/2/4/8, widths 1, 3 and 5, formats RGB and LUMINANCE)
  - `client_memory_overwritten_after_call_is_not_seen`
  - `cube_completeness`
  - `npot_generate_mipmap_invalid_operation`
  - `tex_parameter_queries`
  - `delete_bound_texture_unbinds_all_units`
  - `queries_make_no_device_calls`
  - Executor: `texture_upload_reads_src_once`, `texture_image_size_above_limit_faults`
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** native and executor tests, then dEQP on Firefox: `functional.negative_api.texture` and `functional.state_query.texture`. Record the results.
- [ ] **Step 5: Commit** `GPU: Model GLES2 textures and formats`.

### Task 6: Renderbuffers, framebuffers, and reads and clears through them

**Files:**
- Modify: `crates/kandelo-gl/src/gles/` (a new `framebuffer.rs`), `kgpu-stream`, executor, `webgl2-backend.ts` and its double.
- Test: native tests, executor tests, dEQP.

**Interfaces:**
- Produces:
  - `glGenRenderbuffers`, `glDeleteRenderbuffers`, `glBindRenderbuffer`, `glIsRenderbuffer`;
  - `glRenderbufferStorage` (`GL_RGBA4`, `GL_RGB565`, `GL_RGB5_A1`, `GL_DEPTH_COMPONENT16`, `GL_STENCIL_INDEX8`), `glGetRenderbufferParameteriv`;
  - `glGenFramebuffers`, `glDeleteFramebuffers`, `glBindFramebuffer`, `glIsFramebuffer`;
  - `glFramebufferRenderbuffer`, `glFramebufferTexture2D`, `glGetFramebufferAttachmentParameteriv`;
  - `glCheckFramebufferStatus`, modeled per §4.4.5 including `GL_FRAMEBUFFER_INCOMPLETE_DIMENSIONS`.

  WebGL 2 enforces stricter combinations (for example depth+stencil attachment rules). Where WebGL 2 would reject a combination ES2 allows, the model reports `GL_FRAMEBUFFER_UNSUPPORTED` (allowed by §4.4.5) rather than letting the executor fault.
- Behavior:
  - `glClear` and `glReadPixels` target the bound framebuffer. An incomplete one gives `GL_INVALID_FRAMEBUFFER_OPERATION`.
  - `glReadPixels` honors `GL_PACK_ALIGNMENT`. The driver reads tight rows and scatters them into the client layout when padding is needed.
  - `GL_IMPLEMENTATION_COLOR_READ_FORMAT` and `TYPE` follow the bound framebuffer's color format.
  - Deleting an attached object detaches it from the currently bound framebuffer only (§4.4.4).
- Produces, as stream ops: `RenderbufferCreate`, `RenderbufferDestroy`, `RenderbufferStorage`, `FramebufferCreate`, `FramebufferDestroy`, `FramebufferAttach {fb, attachment, kind, name, target, level}` and `FramebufferBind {fb}` (0 means the current EGL surface).

- [ ] **Step 1: Write failing tests.**
  - `completeness_matrix_per_4_4_5`
  - `unsupported_combinations_report_unsupported`
  - `delete_attached_detaches_from_bound_only`
  - `read_pixels_pack_alignment_odd_widths`
  - `clear_and_read_through_fbo_texture`
  - `incomplete_fbo_clear_invalid_framebuffer_operation`
  - `queries_make_no_device_calls`
  - Executor: `attach_unknown_object_faults` and `read_from_fbo`.
  - Browser spec additions in `kgpu-egl-clear.spec.ts`: clear into a texture-backed FBO and read back.
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** native and executor tests, then dEQP on Firefox: `functional.fbo.api`, `functional.fbo.completeness`, `functional.state_query.fbo`, `functional.state_query.rbo` and `functional.negative_api.buffer` (all cases now). Record the results.
- [ ] **Step 5: Commit** `GPU: Model GLES2 framebuffers and renderbuffers`.

### Task 7: Slice validation on three engines and docs

**Files:**
- Modify:
  - `docs/graphics/kgpu-conformance.md`
  - `docs/architecture.md` (kgpu section: the driver's state model, objects, the dEQP test-support build and known gaps)
  - `docs/plans/2026-11-27-rust-gpu-driver-design.md`: Delivery slices. Record D1 (runner moved to slice 3) and D2 (drawing moved to slice 4).

- [ ] **Step 1: Run dEQP with `--stack kgpu`** on Firefox, then WebKit, then Chromium, one engine at a time. The selection is the union of the families above:

  ```
  info
  functional.prerequisite
  functional.implementation_limits
  functional.color_clear
  functional.state_query.{boolean,integers,floats,string,buffer_object,texture,fbo,rbo}
  functional.negative_api.{state,buffer,texture,fragment}
  functional.fbo.{api,completeness}
  ```

  Expected: every case is Pass, or NotSupported with dEQP's stated reason. A failure or crash is either fixed at its layer or recorded with its cause, if it depends on shaders (slice 4). Cases that call a shader function abort by design (D3) and are listed as "needs slice 4".
- [ ] **Step 2: Run** these checks:
  - `cargo test -p kandelo-gl -p kgpu-stream -p kandelo-gpu-executor --target aarch64-apple-darwin`
  - `cd host && npx vitest run test/kgpu-*.test.ts`
  - `kgpu-clear.spec.ts` and `kgpu-egl-clear.spec.ts` on all three engines
  - `scripts/check-abi-version.sh`
- [ ] **Step 3: Update the docs** with exact counts per family and engine.
- [ ] **Step 4: Commit** `Docs: Record kgpu GLES2 state-model conformance`.
