# Rust GPU slice 4b: GLSL ES 3.00 output, uniforms, vertex arrays and drawing — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `kandelo-gl` renders with GLES2: shaders emitted as GLSL ES 3.00 and run by the GPU worker, uniforms, vertex attribute arrays (buffer and client memory), `glDrawArrays`/`glDrawElements` with the full draw state. The whole dEQP-GLES2 suite runs on the new stack in Firefox, WebKit and Chromium.

**Architecture:**
- `kandelo-glsl` gains an emitter. It turns a linked program's checked IR into GLSL ES 3.00 that WebGL 2 accepts, and records the source-to-emitted name and location map.
- At link, the driver sends the emitted sources to the executor through the kgpu stream. The executor compiles and links them in WebGL 2. A WebGL refusal of a program the driver accepted is a driver defect: the context faults and the driver writes a diagnostic.
- The driver models uniform values and vertex state. At draw time it sends only what changed: uniform uploads, attribute bindings and draw state, then the draw.
- Ruling S15's buffer twins give each GLES2 buffer an element-typed and an other-typed WebGL buffer, as uses require.

**Tech stack:** Rust no_std (`kandelo-glsl`, `kandelo-gl`), `kgpu-stream`, `gpu-executor`, `host/src/kgpu` (WebGL 2), glslang (Nix) as an ES 3.00 validator oracle, and dEQP-GLES2 `--stack kgpu`.

**Spec:** `docs/plans/2026-11-27-rust-gpu-driver-design.md`. Its slice 4 entry lists the 4b obligations: uniform state belongs to the executable; sampler-array indexing; out-of-range dynamic indices; attribute aliasing; precision; shader extensions.

The authorities are at registry.khronos.org:
- OpenGL ES 2.0.25 (§2.7–2.8 vertex arrays, §2.10.4 uniforms, §3.x rasterization, §4.1 per-fragment operations);
- GLSL ES 1.00.17 and GLSL ES 3.00.6;
- WebGL 2.0 (its differences from ES 3.0, §5–6).

The slice 3 and 4a ledgers (`.superpowers/sdd/2026-11-28-rust-gpu-slice3-plan/progress.md`, `…-slice4a-plan/progress.md`) hold rulings S1–S17b and E1–E12.

**Scope decisions (controller, under the maintainer's speed authorization, 2026-11-28):**

- **F1. Index with a select chain, not by unrolling.** Where ES 1.00 allows a sampler array to be indexed by a loop index and ES 3.00 needs a constant, the emitter rewrites `s[i]` as a select chain over the array's constant indices: `i == 0 ? texture(s[0], …) : i == 1 ? …`. Unrolling is not needed. An index outside the array then selects the last element; see F2.
- **F2. Out-of-range dynamic indices are clamped** to `[0, size-1]` for every array, vector and matrix the full language of E8 lets a program index dynamically. A read returns the clamped element. A write to an out-of-range index is dropped: the emitter guards the store. GLSL ES leaves this undefined. Clamping is defined, cheap and keeps the GPU from faulting. WebGL 2's robust access already prevents memory faults; this makes the result deterministic.
- **F3. Attribute aliasing.** When two active attributes share a location (E12), the emitter declares one `in` of the widest type at that location and gives each GLSL name a view of it, for example `vec4 _a; #define a _a.x`-style accessors emitted as real expressions. The vertex array state for that location is shared, as ES 2.0 requires.
- **F4. Shader extension: `GL_OES_standard_derivatives` is exposed** (`dFdx`, `dFdy` and `fwidth` are core in ES 3.00). It is commonly used, and the macro and `#extension` rules come from 4a's preprocessor. No other shader extension in this slice.
- **F5. Constant-color blending.** ES 2.0 allows `CONSTANT_COLOR`/`ONE_MINUS_CONSTANT_COLOR` mixed with `CONSTANT_ALPHA`/`ONE_MINUS_CONSTANT_ALPHA` in one blend equation; WebGL 2 refuses the mix (WebGL 2 §5.13 rule inherited from WebGL 1 §6.13).
  - The executor lowers such a draw when the blend color's RGB channels all equal its alpha, since the two factors are then the same value. It substitutes one factor family.
  - Otherwise the driver reports the draw as a documented boundary: one `kandelo-gl:` diagnostic per context and `GL_INVALID_OPERATION`. This is a known gap recorded in `docs/graphics/kgpu-conformance.md`, never an executor fault.
- **F6. `GL_FIXED` vertex attributes** are converted to float by the driver when it stages the data. WebGL 2 has no FIXED type. Buffer-sourced FIXED data uses a converted shadow twin, built as in S15 from the driver's copy of the data, which the driver keeps for FIXED-used buffers.
- **F7. Client-memory vertex and index arrays** are copied at draw time into a driver staging allocation sized from the draw's vertex range. For `glDrawElements` with client or buffer indices, the range comes from scanning the indices in the driver; buffer-sourced indices are kept shadowed in the driver for this. They are held until the draw retires (S12/S13 rules).

## Global constraints

- **Clean room.** Never read or port `host/src/webgl/**`, `libc/glue/libglesv2_stub.c`, `libc/glue/libegl_stub.c`, `libc/glue/gl_abi.h`, or the architecture doc's description of their internals.
- **The model is authoritative.**
  - `glGetUniform*`, `glGetVertexAttrib*`, every `glGet*`, `glIs*` and `glGetError` answer from the model with no kgpu call.
  - Draw-time errors are decided by the driver: `INVALID_FRAMEBUFFER_OPERATION`, `INVALID_ENUM` and `INVALID_VALUE` on counts, and `INVALID_OPERATION` with no current program or an invalid sampler setup per `glValidateProgram` rules. The executor never decides a GL error.
- **Never wait unless the GPU must answer.** Draws, uniform uploads and program creation submit without waiting.
- **Emitted shaders must be valid GLSL ES 3.00 within WebGL 2's rules.** That means:
  - no `webgl_`/`_webgl_` identifiers and no identifiers longer than 1024 characters;
  - constant-index sampler access;
  - only WebGL 2 extensions that exist.
- **Stream versioning, ABI and repository rules as in slice 3:**
  - Bump `KGPU_STREAM_VERSION` per task that adds ops; the header lives in `crates/kgpu-stream/include`.
  - The program ABI digest stays unchanged.
  - Use `scripts/dev-shell.sh` for every build and test. Run one vitest or Playwright run at a time.
  - Never use `git stash`, `git reset --hard` or `git checkout -- <path>`. Stage explicit paths.
  - Commit titles use `Area: Purpose`, and commit bodies wrap at 72 columns.
  - No world builds, `prepare-browser`, `setup --all` or the whole host suite. Stop if free disk falls below 5 GiB.

## Review focus

1. **A draw whose vertex range exceeds the bound buffers.**
   - Indices past the end of an attribute's buffer must not fault the executor or read guest memory outside the staged range.
   - WebGL 2 refuses out-of-range indexed draws with `INVALID_OPERATION`. The driver must check the range first.
   - ES 2.0 leaves the result undefined: here the draw is skipped with no GL error, plus one diagnostic per context. A context loss is not acceptable.

   Pinned in Task 5.
2. **The app overwrites client arrays after the draw call.** The draw must use the data as of the call (F7). Pinned in Task 4.
3. **A failed relink of the current program** keeps rendering with the old executable and its uniform values (§2.10.3). Pinned in Task 3.
4. **Uniform calls of the wrong type, size or location:**
   - wrong type or size → `INVALID_OPERATION`;
   - location −1 → silently ignored;
   - a `count` greater than 1 for a non-array → `INVALID_OPERATION`;
   - `glUniform1i` for samplers only, with an out-of-range unit → `INVALID_VALUE`.

   Per §2.10.4. Pinned in Task 3.
5. **Hostile index data.** A huge `glDrawElements` count over a small index buffer → `INVALID_OPERATION` (range check, §2.8 as WebGL requires). A count overflowing staging → `GL_OUT_OF_MEMORY`. Never a fault. Pinned in Task 5.

---

### Task 1: GLSL ES 3.00 emitter

**Files:**
- Create: `crates/kandelo-glsl/src/emit/*.rs`
- Test: `crates/kandelo-glsl/tests/emit_oracle.rs`, plus unit tests

**Interfaces:**
- Produces:

```rust
pub struct Emitted { pub vertex: String, pub fragment: String,
                     pub attributes: Vec<(u32 /*location*/, String /*emitted name*/)>,
                     pub uniforms: Vec<(i32 /*driver location*/, String /*emitted path*/)> }
pub fn emit(program: &LinkedProgram) -> Emitted;
```

- Rewrites, per the 2026-11-28 research recorded in the slice 4a plan context; the design doc lists the obligations:
  - `#version 300 es` first.
  - Fully macro-expanded text.
  - Each user identifier renamed with a fixed prefix (`_k`), with the map kept.
  - Built-in constants emitted as literals.
  - `attribute` → `layout(location=N) in`, with aliased locations per F3.
  - `varying` → `out`/`in`.
  - `gl_FragColor`/`gl_FragData` → a `layout(location=0) out highp vec4`, with `gl_FragData` through a temporary array copied out at the end.
  - `texture2D*`/`textureCube*`/`*Proj*`/`*Lod*` → the `texture*` family.
  - Explicit resolved precision on every declaration.
  - Invariance on vertex outputs only.
  - Sampler-array indexing per F1.
  - Dynamic indexing clamped per F2.
  - `GL_OES_standard_derivatives` per F4.
- The emitter is a pure function, with no allocation beyond the output strings and bounded by input size.

- [ ] **Step 1: Write failing tests.**
  - `emits_version_300_es_first`, `renames_reserved_es3_identifiers`, `texture_function_mapping`, `fragdata_dynamic_index_via_temp`, `sampler_loop_index_select_chain`, `dynamic_index_clamped`, `aliased_attributes_share_one_input`, `invariance_only_on_outputs`, `precision_explicit_everywhere`.
  - Oracle: `emit_oracle.rs` emits every program built from the dEQP corpus's passing cases (1,774 pass plus 4 build_successful). Each emitted pair must validate with `glslangValidator` as GLSL ES 300 (`--target-env` not needed; `-S vert/frag`). It must also link, checked with glslang's linker for both stages. There are zero exceptions; any failure is an emitter defect.
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the crate tests and the oracle (PASS). Record the probe size.
- [ ] **Step 5: Commit** `GPU: Emit GLSL ES 3.00 from linked GLSL ES 1.00 programs`.

### Task 2: Executor programs

**Files:**
- Modify: `crates/kgpu-stream`, `crates/gpu-executor`, `host/src/kgpu/webgl2-backend.ts` and its double, `crates/kandelo-gl/src/gles/program.rs`
- Test: stream, executor, double and driver tests, plus a Node end-to-end test

**Interfaces:**
- Produces, as stream ops: `ProgramCreate {name, vs: buffer index, fs: buffer index, attribute_count, then (location, name-offset) pairs, uniform_count, then (driver location, emitted-name offset) pairs}`, `ProgramDestroy {name}` and `ProgramUse {name}` (0 for none).
  - The executor compiles and links in WebGL 2, binds attribute locations before linking, and resolves each uniform's `WebGLUniformLocation` once.
  - A compile or link failure faults the context with `EPROTO`. The info log can't reach the guest through the completion record, so the GPU worker writes it to the worker console; the driver's diagnostic names the program.
- Driver: on a successful `glLinkProgram`, it emits and sends `ProgramCreate` (no wait). `glUseProgram` sends `ProgramUse` lazily at the next draw. Deleting sends `ProgramDestroy` once the program is not in use (§2.10.3 deferred deletion).
- Limits: the executor mirrors `MAX_PROGRAMS_PER_CONTEXT` (4,096) and the driver raises `GL_OUT_OF_MEMORY` at it.

- [ ] **Step 1: Write failing tests.**
  - `program_create_compiles_and_links_in_double`
  - `webgl_link_failure_faults_with_eproto`
  - `use_and_destroy_lifecycle`
  - `deferred_destroy_after_use_ends`
  - Node end to end over the double: create, link and use a program without a draw (it submits only).
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.** Make the double compile through a minimal GLSL ES 3.00 acceptor, or by calling glslang. Choose the smaller option that still catches invalid output; a double that accepts anything is not allowed.
- [ ] **Step 4: Run** the tests, `build-archive.sh` and the executor wasm build (PASS).
- [ ] **Step 5: Commit** `GPU: Create GLSL programs in the GPU worker`.

### Task 3: Uniforms

**Files:**
- Modify: `crates/kandelo-gl/src/gles/{program.rs,entry.rs,stubs.rs}`, `kgpu-stream`, executor, backend and its double
- Test: driver and executor tests, plus dEQP

**Interfaces:**
- `glUniform{1,2,3,4}{f,i}{,v}` and `glUniformMatrix{2,3,4}fv` (transpose must be `GL_FALSE`, else `INVALID_VALUE`), plus `glGetUniformfv`/`iv`.
- Values live in storage owned by the executable (`Arc<LinkedProgram>` plus `UniformStorage`). They start at 0 after each successful link, sampler units included.
- Errors per §2.10.4 and Review focus 4.
- Upload: a dirty set per executable. At the next draw that uses it, send `UniformData {program, driver location, count, type, data: inline for 16 values or fewer, else a buffer index}`.
- Sampler units are uniforms with `glUniform1i`. Validation at draw time uses §2.10.5's rule against the per-unit texture bindings.

- [ ] **Step 1: Write failing tests.**
  - `uniform_type_and_size_errors`, `location_minus_one_ignored`, `values_reset_on_link`
  - `failed_relink_keeps_old_values` (Review focus 3)
  - `get_uniform_round_trip`, `sampler_unit_range`
  - `dirty_uploads_only_changed_locations`
  - `uniform_queries_make_no_device_calls`
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the native and executor tests, then dEQP Firefox `functional.uniform_api.value.*` (once Task 5 can draw; here the query parts) and `functional.negative_api.shader`. Expect the uniform crashes there to be gone.
- [ ] **Step 5: Commit** `GPU: Implement GLES2 uniforms`.

### Task 4: Vertex arrays, buffer twins and client arrays

**Files:**
- Modify: `crates/kandelo-gl/src/gles/{state.rs,buffer.rs,draw.rs (new)}`, `kgpu-stream`, executor, backend and its double
- Test: driver, executor, double and Node tests

**Interfaces:**
- **Ruling S15 twins.** The executor keeps up to two WebGL buffers per GLES2 buffer, element-typed and other-typed, each created lazily at first use of that kind (the kind is known at draw time).
  - The second twin is seeded with `getBufferSubData` from the first, inside the GPU worker.
  - Data ops update every twin that exists.
  - The element twin is filled through `ELEMENT_ARRAY_BUFFER` with a dedicated upload VAO bound.
- **Vertex arrays.** The driver models attribute state per ES 2.0 (slice 3 Task 2). The executor keeps one VAO per context and applies `AttribPointer {index, buffer, size, type, normalized, stride, offset}`, `AttribEnable` and `AttribCurrent` (for disabled arrays) only when they change.
- **Client arrays (F7)** and **`GL_FIXED` (F6)** are staged by the driver per draw.
- **Aliasing (F3):** attribute state per location.

- [ ] **Step 1: Write failing tests.**
  - `twins_created_lazily_and_seeded` (executor plus double; the double must model WebGL 2 §5.1 types)
  - `buffer_used_as_both_kinds`
  - `client_array_overwritten_after_draw_is_not_seen` (Review focus 2)
  - `fixed_attributes_converted`
  - `disabled_array_uses_current_value`
  - `attrib_state_sent_only_when_changed`
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the tests (PASS).
- [ ] **Step 5: Commit** `GPU: Model vertex arrays and buffer twins for drawing`.

### Task 5: Draws and the full draw state

**Files:**
- Modify: `crates/kandelo-gl/src/gles/{draw.rs,state.rs,entry.rs,stubs.rs}`, `kgpu-stream`, executor, backend and its double
- Create: `programs/kgpu-egl-triangle.c` and `apps/browser-demos/test/kgpu-egl-triangle.spec.ts`
- Test: driver tests, executor tests, a Node test over the double, and browser specs

**Interfaces:**
- `glDrawArrays` and `glDrawElements` (`UNSIGNED_BYTE`/`UNSIGNED_SHORT` indices; `UNSIGNED_INT` only with `GL_OES_element_index_uint`, which is not exposed in this slice).
- Draw-time validation:
  - mode and type enums;
  - negative count or first → `INVALID_VALUE`;
  - an incomplete framebuffer → `INVALID_FRAMEBUFFER_OPERATION`;
  - no current program → the draw does nothing, with no error, per ES 2.0. Check §2.10's "undefined"; follow the spec and document the choice;
  - Review focus 1 and 5.
- **Draw state:** extend `SetState` (or add a `DrawState` op) with everything slice 3 modeled but did not encode:
  - blend (enable, equations, factors, color), with F5;
  - depth (test, func, mask, range), stencil (test, func/op/mask per face, ref clamp);
  - cull face and front face; polygon offset (factor, units, enable);
  - sample coverage and alpha-to-coverage; dither; line width (WebGL's range);
  - viewport, scissor and color mask, already encoded.

  Sent only when changed.
- **Sampler bindings:** at draw time, bind textures to units per the program's sampler uniforms. Texture completeness per §3.8.2: an incomplete texture samples as (0,0,0,1), so the executor binds a 1x1 black-opaque texture for it.
- **Ops:** `Draw {mode, first, count}` and `DrawIndexed {mode, count, type, offset}`.

- [ ] **Step 1: Write failing tests.**
  - `draw_validation_errors`
  - `out_of_range_indexed_draw_skipped_with_diag` (Review focus 1)
  - `huge_count_over_small_buffer` (Review focus 5)
  - `incomplete_texture_samples_black`
  - `blend_constant_mix_lowered_or_refused` (F5)
  - `state_sent_only_when_changed`
  - Node: draw a triangle over the double and read back.
  - Browser spec `kgpu-egl-triangle.spec.ts`: an RGB triangle, read back, with exact pixels at the center and corners.
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the native, executor and Node tests, then `build-programs.sh` and the triangle spec on Firefox, WebKit and Chromium.
- [ ] **Step 5: Commit** `GPU: Draw with GLES2 on kandelo-gl`.

### Task 6: dEQP rendering families on Firefox

**Files:**
- Modify: whatever the failures' owning layers are.
- Modify: `docs/graphics/kgpu-conformance.md`.

- [ ] **Step 1: Run dEQP-GLES2** with `--stack kgpu` on Firefox over the rendering families, one family at a time, in the order below. Use 25-case chunks. Rebuild the dEQP package first.

  ```
  functional.shaders
  functional.uniform_api
  functional.vertex_arrays
  functional.draw
  functional.fragment_ops
  functional.texture
  functional.fbo
  functional.clipping
  functional.rasterization
  functional.default_vertex_attrib
  functional.buffer
  functional.lifetime
  functional.depth_range
  functional.dither
  functional.light_amount
  functional.polygon_offset
  functional.depth_stencil_clear
  functional.read_pixels
  functional.flush_finish
  functional.multisample
  ```
- [ ] **Step 2: Triage every Fail and Crash.** Classify each as:
  - a driver-model or emitter defect: fix it at the owning layer, as its own commit, with a native test where possible;
  - an executor or backend defect: fix it, with a test;
  - a WebGL 2 boundary (for example, precision WebGL doesn't guarantee): record it in the conformance doc with dEQP's case name and the reason, and never paper over it;
  - an engine defect: per the runtime-workaround registry rules.

  Cases dEQP reports as NotSupported must carry dEQP's own reason.
- [ ] **Step 3: Rerun the families** until each is Pass, NotSupported or a recorded boundary.
- [ ] **Step 4: Commit** fixes as you go, then the results: `Docs: Record kgpu dEQP rendering results on Firefox`.

### Task 7: Three engines, crossing remeasure, docs

- [ ] **Step 1: Run the whole dEQP-GLES2 suite** (`all`) with `--stack kgpu` on Firefox, WebKit, then Chromium, one engine at a time, through agent-job. Record the per-family counts.
- [ ] **Step 2: Remeasure the crossing bench** (`kgpu-crossing-bench.spec.ts`) with draws (the design doc asks for this once draws exist). Add a draw-heavy variant. Record it in `docs/measurements/`. Change the crossing style only if the slice 1 rule is met (a win beyond spread on at least two engines).
- [ ] **Step 3: Run** these:
  - `cargo test -p kandelo-glsl -p kandelo-gl -p kgpu-stream -p kandelo-gpu-executor --target aarch64-apple-darwin`;
  - `cd host && npx vitest run test/kgpu-*.test.ts`;
  - all kgpu browser specs on three engines;
  - `scripts/check-abi-version.sh`.
- [ ] **Step 4: Docs.**
  - The architecture doc: the emitter, programs, uniforms, vertex arrays, draws, F1–F7 as product behavior, and known gaps.
  - The design doc's slice 4 entry: done, with deviations.
  - The conformance doc: the full suite per engine.
- [ ] **Step 5: Commit** `Docs: Record kgpu GLES2 rendering on three engines`.
