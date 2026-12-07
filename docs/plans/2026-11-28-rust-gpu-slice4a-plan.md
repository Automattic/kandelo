# Rust GPU slice 4a: GLSL ES 1.00 front end, linker and program API — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `kandelo-gl` compiles and links GLSL ES 1.00 shaders itself. It decides compile and link status, info logs and reflection exactly as GLSL ES 1.00.17 and OpenGL ES 2.0.25 require, and it implements the GLES2 shader and program API. Nothing renders yet (slice 4b).

**Architecture:** A new no_std crate, `crates/kandelo-glsl`, holds the preprocessor, lexer, parser, semantic checker, Appendix A limits, linker and reflection. It is a pure library with no GL or device dependency. `kandelo-gl` uses it for `glCompileShader` and `glLinkProgram`, and keeps the GL objects and their state. All answers come from the model; no kgpu call is made.

**Tech stack:** Rust no_std + alloc; dEQP's `data/gles2/shaders/*.test` corpus from the pinned VK-GL-CTS source, used as native tests; `glslangValidator` from Nix as a native differential oracle; dEQP-GLES2 in browsers via `--stack kgpu`.

**Spec:** `docs/plans/2026-11-27-rust-gpu-driver-design.md` (slice 4: "GLSL ES 1.00 front end, link rules, reflection and GLSL ES 3.00 output"). The authorities are the GLSL ES 1.00.17 specification (including Appendix A) and OpenGL ES 2.0.25 §2.10 and §6.1.8, at registry.khronos.org. Slice 3's plan and ledger describe the driver as it stands: `docs/plans/2026-11-28-rust-gpu-slice3-plan.md` and `.superpowers/sdd/2026-11-28-rust-gpu-slice3-plan/progress.md`, rulings S1–S17.

**Scope decisions (controller, under the maintainer's speed authorization, 2026-11-28):**

- **E1. Slice 4 splits into 4a (this plan) and 4b.** 4b covers the GLSL ES 3.00 emitter, executor program objects, uniforms, vertex arrays with ruling S15's buffer twins, draws and draw state, and the rendering families. The front end is about 11–17k lines on its own, according to research on 2026-11-28 (ANGLE, Mesa and glslang component sizes; no Rust crate fits). 4a is checked by status and reflection alone, which keeps its feedback loop fast and native.
- **E2. Write our own front end.**
  - **naga's GLSL front end** rejects `#version 100` and drops GL uniform names and precision.
  - **glsl-lang and glsl** are parsers only, are not version-aware for ES 1.00 keywords, and need std.
  - **glslang** is C++, emits no GLSL, and would add 0.5–0.9 MB to every program.

  We may fork the `pp-rs` preprocessor (BSD-3-Clause) as a base, porting it to `alloc` and keeping its license notice. Mesa, ANGLE and glslang may be read as design references; don't copy code from them. The clean-room rule covers only Kandelo's old GL stack.
- **E3. The dEQP shader corpus becomes a native test.** Of the `.test` cases, 1,000 expect `compile_fail`, 10 `link_fail` and 4 `build_successful`. The rest compile and link, and render in 4b. A native harness runs every case's shaders through `kandelo-glsl`, so status and the expected failures are checked in seconds.
  - The corpus is derived at test time from the pinned VK-GL-CTS archive. That is the same URL and sha256 as `packages/registry/graphics-cts/package.toml`, staged through the package source-staging helper. It is not committed. A missing corpus fails the test loudly and never skips it.
- **E4. glslang is the differential oracle, not a component.** A native test runs `glslangValidator` (added to `flake.nix` if missing; host tools come from Nix) over the corpus. It asserts that our compile status agrees with glslang's for ES 100, and records each disagreement with the side the spec supports. Where the spec and dEQP agree, they win over glslang.
- **E5. Size budget.** Record the archive size before and after each task. Target: the whole front end adds at most 500 KB to `libkandelo_gl.a`. Report it if exceeded; don't stop.

## Global constraints

- **Clean room.** Never read or port `host/src/webgl/**`, `libc/glue/libglesv2_stub.c`, `libc/glue/libegl_stub.c`, `libc/glue/gl_abi.h`, or the architecture doc's description of their internals.
- **no_std + alloc.** `kandelo-glsl` must build for `sdk/rust/wasm32-unknown-kandelo.json`. Use `core::f32`/`f64` methods or `libm` (an allowed dependency) for constant folding of built-ins. No other new dependencies without a stated reason.
- **The model is authoritative.** Compile and link status, info logs, `glGetShaderiv`, `glGetProgramiv`, `glGetActive*`, `glGet*Location` and `glGetAttachedShaders` answer from the model with no kgpu call. Pin this with `FakeDevice::calls()`.
- **Diagnostics.** Info logs are UTF-8 text. Each error line starts with `ERROR: <source string>:<line>: `. A compile failure always has a non-empty log; a success may have an empty one.
- **Limits** are the values slice 3 already reports: `GL_MAX_VERTEX_ATTRIBS 16`, `GL_MAX_VERTEX_UNIFORM_VECTORS 256`, `GL_MAX_FRAGMENT_UNIFORM_VECTORS 224`, `GL_MAX_VARYING_VECTORS 15`, `GL_MAX_TEXTURE_IMAGE_UNITS 16`, `GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS 16`, `GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS 32`, `GL_MAX_DRAW_BUFFERS 1`. The `gl_Max*` built-in constants equal them.
- **Exposed shader extensions in 4a: none.** `GL_EXTENSIONS` stays as slice 3 leaves it. `#extension` with `require` on any extension fails to compile, and `enable`/`warn` warns. `GL_OES_standard_derivatives` and similar are 4b decisions.
- **Repository rules.**
  - Use `scripts/dev-shell.sh` for every build and test. Run one vitest or Playwright run at a time.
  - Never use `git stash`, `git reset --hard` or `git checkout -- <path>`. Stage explicit paths.
  - Commit titles use `Area: Purpose`, and commit bodies wrap at 72 columns.
  - Host triple: `aarch64-apple-darwin`.
  - No world builds, `prepare-browser`, `setup --all` or the whole host suite.
  - Stop and report if free disk falls below 5 GiB.

## Review focus

1. **Hostile or huge shader source.** Deep nesting, a 1 MiB source string, macro recursion and `#if` overflow must end in a compile error, never a stack overflow, panic or hang. Bound recursion depth (parser and preprocessor) and macro expansion size. Pinned in Tasks 1–2.
2. **Shader source copied at `glShaderSource`.** The app may free the strings right after the call. `GL_SHADER_SOURCE_LENGTH` and `glGetShaderSource` reproduce the concatenation with a NUL terminator, and length −1 means NUL-terminated. Pinned in Task 5.
3. **Relinking and deleting while in use** (ES 2.0.25 §2.10.3):
   - A failed relink keeps the previous executable and its reflection for the current program.
   - `glDeleteProgram` on the current program defers deletion.
   - `glDeleteShader` on an attached shader defers deletion until it is detached.

   Pinned in Task 5.
4. **Attribute aliasing and `glBindAttribLocation` before link.**
   - Bindings take effect only at the next link.
   - `glBindAttribLocation` with a `gl_` prefix → `GL_INVALID_OPERATION`.
   - Aliased bindings link (ES 2.0 allows it); the aliasing is recorded for 4b.
   - Too many attributes → link fail.

   Pinned in Task 4.
5. **Precision and default-precision rules** (§4.5): no default float precision in the fragment shader is an error, and uniform precision must match across stages at link. Pinned in Tasks 3–4.

---

### Task 1: The `kandelo-glsl` crate, preprocessor and corpus harness

**Files:**
- Create:
  - `crates/kandelo-glsl/{Cargo.toml,src/lib.rs,src/pp/*.rs,src/source.rs,src/log.rs}`
  - `crates/kandelo-glsl/tests/deqp_corpus.rs`
  - the corpus staging tool: an `xtask` subcommand, `cargo xtask deqp-glsl-corpus <out-dir>`, that stages the pinned VK-GL-CTS archive (URL and sha256 from `packages/registry/graphics-cts/package.toml`) and extracts `data/gles2/shaders/*.test`
- Modify: the root `Cargo.toml` workspace members; `crates/kandelo-gl/Cargo.toml`, which depends on `kandelo-glsl`.
- Test: preprocessor unit tests, plus `deqp_corpus.rs` (preprocessor cases only in this task).

**Interfaces:**
- Produces:

```rust
pub enum Stage { Vertex, Fragment }
pub struct Diagnostics { /* ordered errors and warnings */ }
impl Diagnostics { pub fn has_errors(&self) -> bool; pub fn log(&self) -> String; }
pub fn preprocess(stage: Stage, sources: &[&str], diags: &mut Diagnostics) -> Option<Vec<Token>>;
```

- Preprocessor behavior (GLSL ES 1.00.17 §3.4):
  - `#version 100` only, and only as the first directive (after comments and whitespace). Any other value fails.
  - Defines `GL_ES 1`, `__VERSION__ 100`, `__LINE__`, `__FILE__` (the source-string number) and `GL_FRAGMENT_PRECISION_HIGH 1` (fragment stage only).
  - `#define`/`#undef`, with redefinition rules; `#if`/`#ifdef`/`#ifndef`/`#elif`/`#else`/`#endif` with `defined`; `#error`; `#pragma`; `#extension` (see the global constraints); `#line`.
  - No `\` line continuation.
  - `__` in a macro name is reserved: defining one is an error. A `GL_` prefix is reserved.
  - Limits: macro expansion depth 64, total expanded tokens 1,000,000, `#if` nesting 64. Each is a compile error when exceeded.
- Produces: `deqp_corpus.rs` reads the corpus directory from `KANDELO_DEQP_GLSL_CORPUS`. If the variable is unset or the directory is missing, it fails with the command to run. It parses the `.test` format: cases, `expect`, `version`, `vertex`/`fragment`/`both` blocks, and `${DECLARATIONS}`-style placeholders, per dEQP's `glsShaderLibrary` format. Read that format from the dEQP source as a test-format reference.
  - It runs a `Stage`-aware pipeline function supplied by the crate. In Task 1 that pipeline is preprocess-only; later tasks extend it.
  - It reports per-file counts: agree, disagree and not-yet-checked.
  - A case's expectation is checked only when the pipeline's current depth can decide it. For example, Task 1 checks preprocessor `compile_fail` cases whose error comes from the preprocessor, recorded in a checked-in allowlist of case names per depth. Later tasks widen it.
  - The test asserts there is no disagreement among checked cases. It never deletes a case from the corpus.

- [ ] **Step 1: Write failing tests.**
  - `version_must_be_100_and_first`
  - `predefined_macros`
  - `no_line_continuation`
  - `reserved_macro_names_fail`
  - `if_expression_semantics` (§3.4: integer arithmetic, `defined`, short-circuit, division by zero → error)
  - `expansion_limits_are_errors` (recursive macro, deep `#if`, a 1 MiB source)
  - `extension_require_fails_enable_warns`
  - the corpus test over `shaders/preprocessor.test` (532 cases)
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.** If forking `pp-rs`, keep its license file and notice in `crates/kandelo-glsl/src/pp/` and note the fork in the crate README.
- [ ] **Step 4: Run**
  - `cargo xtask deqp-glsl-corpus target/deqp-glsl-corpus`;
  - `KANDELO_DEQP_GLSL_CORPUS=target/deqp-glsl-corpus scripts/dev-shell.sh cargo test -p kandelo-glsl --target aarch64-apple-darwin` (PASS);
  - a wasm32 no_std build check of the crate. Use the `build-archive.sh` path, since `kandelo-gl` depends on it now. Record the archive size.
- [ ] **Step 5: Commit** `GPU: Add the GLSL ES 1.00 preprocessor and dEQP corpus harness`.

### Task 2: Lexer, parser and AST

**Files:**
- Create: `crates/kandelo-glsl/src/{lex.rs,ast.rs,parse.rs}`
- Test: unit tests, plus the corpus.

**Interfaces:**
- Produces: `pub fn parse(stage: Stage, tokens: Vec<Token>, diags: &mut Diagnostics) -> Option<ast::TranslationUnit>`. The AST keeps source positions for diagnostics.
- Behavior:
  - The keyword set is exactly GLSL ES 1.00 §3.7: keywords and reserved words, the latter being errors when used. Identifiers that are keywords only in later GLSL versions (`layout`, `centroid`, `smooth`, `uint`, `sample`, `buffer`, `shared`, `patch` and so on) are legal identifiers.
  - Identifiers starting with `gl_` are reserved (except predeclared built-ins), and `__` anywhere is reserved.
  - Integer literals are decimal, octal or hex with no suffix. Float literals have no `f` suffix.
  - The grammar is GLSL ES 1.00 Chapter 9 (recursive descent). Nesting depth (expressions, statements, scopes) is capped at 256; exceeding it is a compile error.
  - The reserved operators `% & | ^ << >> ~` and their assignment forms are errors.

- [ ] **Step 1: Write failing tests.**
  - `keywords_per_version_1_00` (each later-GLSL keyword is accepted as an identifier; each §3.7 reserved word is refused)
  - `reserved_operators_fail` (all 26 corpus cases)
  - `literal_forms`
  - `nesting_limit_is_an_error`
  - `parse_every_corpus_case_that_is_expected_to_pass` (no parse error on the 1,774 passing cases plus 4 `build_successful` cases)
  - Corpus checks: `keywords.test` and `reserved_operators.test`.
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the crate tests and the corpus (PASS). Record the archive size.
- [ ] **Step 5: Commit** `GPU: Parse GLSL ES 1.00`.

### Task 3: Semantic checker, built-ins and constant folding

**Files:**
- Create: `crates/kandelo-glsl/src/{types.rs,scope.rs,builtins.rs,check.rs,fold.rs}`
- Create: `crates/kandelo-glsl/tests/glslang_oracle.rs`
- Modify: `flake.nix` (add glslang, if absent).
- Test: unit tests, the corpus, and the oracle.

**Interfaces:**
- Produces: `pub fn compile(stage: Stage, sources: &[&str]) -> CompiledShader`. It holds the status, the log, and the checked IR: typed AST, symbol table, and uses of built-ins and varyings. It exposes `uniforms()`, `attributes()` (vertex), `varyings()`, `statically_used(name)` and the precision of each declaration.
- Behavior, per GLSL ES 1.00.17 chapters 4–8:
  - types and implicit conversions (there are none in ES 1.00), constructors, swizzles, l-values, qualifiers and their order;
  - scoping and redeclaration, function prototypes and overloads;
  - user functions that overload or redefine built-in functions, exactly as GLSL ES 1.00.17 §6.1 and §8 allow (ES 1.00 differs from ES 3.00 here; the 4b emitter's renaming handles the difference);
  - `return` rules; `discard` in the fragment stage only;
  - precision qualifiers and defaults (§4.5.3: no default float in the fragment shader → error on any float declaration without precision);
  - `invariant` (§4.6);
  - the full built-in function table (§8) with each stage's restrictions (§8.7: bias in the fragment stage only, `*Lod` in the vertex stage only);
  - built-in variables and constants, with `gl_Max*` from the global constraints;
  - constant expressions folded exactly as §4.3.2/§5.10 require. Built-in function folding uses `libm`.
- Appendix A (§A.3–A.5) loop and indexing restrictions are applied here: loop form; constant-index expressions for uniforms, attributes, varyings and samplers per stage; no recursion.

- [ ] **Step 1: Write failing tests.**
  - Per area: `implicit_conversion_is_an_error`, `constructor_rules`, `swizzle_rules`, `lvalue_rules`, `qualifier_order`, `fragment_default_precision_required`, `builtin_stage_restrictions`, `const_folding_matches_spec_examples`, `appendix_a_loops_and_indexing`, `recursion_is_an_error`.
  - Corpus: every `compile_fail` case (1,000) agrees, and every passing case compiles.
  - Oracle: `glslang_agrees_on_compile_status`. Disagreements are listed in a checked-in file with the spec section that decides each one. The test fails on any disagreement that isn't listed.
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the crate tests, the corpus and the oracle (PASS). Record the archive size.
- [ ] **Step 5: Commit** `GPU: Check GLSL ES 1.00 semantics`.

### Task 4: Linker and reflection

**Files:**
- Create: `crates/kandelo-glsl/src/{link.rs,reflect.rs,pack.rs}`
- Test: unit tests, plus the corpus `link_fail` and `linkage` cases.

**Interfaces:**
- Produces:

```rust
pub struct LinkInput<'a> { pub vertex: &'a CompiledShader, pub fragment: &'a CompiledShader,
                           pub attrib_bindings: &'a [(String, u32)] }
pub fn link(input: LinkInput) -> LinkedProgram; // status, log, reflection
pub struct ActiveAttrib { pub name: String, pub ty: u32 /* GL enum */, pub size: i32, pub location: i32 }
pub struct ActiveUniform { pub name: String, pub ty: u32, pub size: i32, pub location_base: i32 }
```

  `LinkedProgram` also records attribute aliasing, the varying set, static uses of `gl_FragColor`/`gl_FragData`/`gl_PointSize`/`gl_FragCoord`/`gl_PointCoord`/`gl_FrontFacing`, and the precision of each uniform.
- Rules (ES 2.0.25 §2.10.3–2.10.4, GLSL ES 1.00.17 §4.3.5, §4.6.4, §10, Appendix A.7):
  - Exactly one vertex and one fragment shader, each compiled successfully.
  - Varyings: every varying the fragment shader statically uses must be declared by the vertex shader with the same type. Invariance must match. Precision may differ.
  - Uniforms of the same name: same type and precision in both stages (structs member by member).
  - `gl_FragCoord` invariance requires `gl_Position` invariance, and so on for the §4.6.4 rules.
  - Packing: uniforms and varyings must fit per the A.7 packing algorithm against the vector limits.
  - Attribute locations: bindings apply, then the rest are assigned to the lowest free locations. Matrices take consecutive columns. More active attributes than `MAX_VERTEX_ATTRIBS` fail. Aliased bindings are allowed.
  - Samplers: each active sampler counts against the per-stage and combined unit limits.
  - Reflection: active means statically used.
    - Uniform arrays are reported as `name[0]` with their size.
    - Struct uniforms are flattened to leaf members (`s.a`, `s.b[0]`).
    - Uniform locations are dense, driver-assigned and stable for a linked program. Each array element and struct leaf has a location.
    - Name lookup per §2.10.4 accepts `name`, `name[0]` and `name[i]`.

- [ ] **Step 1: Write failing tests.**
  - `varying_type_mismatch_fails`, `varying_invariance_mismatch_fails`, `uniform_precision_mismatch_fails`, `fragcoord_requires_position_invariance`
  - `packing_limits` (A.7 examples)
  - `attribute_location_assignment_and_aliasing`, `too_many_attributes_fails`
  - `uniform_reflection_arrays_and_structs`, `location_lookup_forms`
  - The corpus `link_fail` (10) and `linkage.test` (58) agree.
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the crate tests and the corpus (PASS). Record the archive size.
- [ ] **Step 5: Commit** `GPU: Link GLSL ES 1.00 programs and reflect them`.

### Task 5: The GLES2 shader and program API in `kandelo-gl`

**Files:**
- Create: `crates/kandelo-gl/src/gles/program.rs`
- Modify: `crates/kandelo-gl/src/gles/{entry.rs,stubs.rs,state.rs}`, `docs/architecture.md` (kgpu section) and `docs/graphics/kgpu-conformance.md`.
- Test: `crates/kandelo-gl/src/gles/program_tests.rs`, plus dEQP.

**Interfaces:**
- Implemented functions:
  - shaders: `glCreateShader`, `glDeleteShader`, `glIsShader`, `glShaderSource`, `glCompileShader`, `glGetShaderiv`, `glGetShaderInfoLog`, `glGetShaderSource`;
  - `glGetShaderPrecisionFormat`, with values that WebGL 2's precision guarantees on all three engines support (highp float range 127,127 and precision 23; mediump and lowp likewise from the GLSL ES 3.00 minimums, which WebGL 2 implements);
  - `glReleaseShaderCompiler` (a no-op);
  - `glShaderBinary` (always `GL_INVALID_ENUM`: no binary formats);
  - programs: `glCreateProgram`, `glDeleteProgram`, `glIsProgram`, `glAttachShader`, `glDetachShader`, `glGetAttachedShaders`, `glLinkProgram`, `glValidateProgram`, `glGetProgramiv`, `glGetProgramInfoLog`;
  - attributes: `glBindAttribLocation`, `glGetActiveAttrib`, `glGetAttribLocation`;
  - uniforms: `glGetActiveUniform`, `glGetUniformLocation`;
  - `glUseProgram` with a linked program.

  The `glUniform*`, `glGetUniform*` and draw functions stay stubs until 4b.
- Shader and program names share one namespace (§2.10). Using the wrong kind → `GL_INVALID_OPERATION`, and an unknown name → `GL_INVALID_VALUE`.
- `glValidateProgram` checks sampler/unit conflicts per §2.10.5 against the current texture state.
- Errors per §2.10 and §6.1.8.
- `glUseProgram` with a program that failed to link → `GL_INVALID_OPERATION`.
- No kgpu call is made in this task. The executor learns about programs in 4b.

- [ ] **Step 1: Write failing tests.**
  - `shader_program_lifecycle`, `shared_namespace_errors`
  - `source_copied_at_call` (Review focus 2)
  - `relink_failure_keeps_previous_executable`, `deferred_deletes` (Review focus 3)
  - `bind_attrib_location_applies_at_next_link`
  - `get_active_and_location_queries`, `precision_format_values`
  - `program_queries_make_no_device_calls`
- [ ] **Step 2: Run them; confirm they fail.**
- [ ] **Step 3: Implement.** Move the functions out of `stubs.rs`; the header test keeps the lists equal.
- [ ] **Step 4: Run** the native tests, the archive build, `cd host && npx vitest run test/kgpu-gl-link.test.ts`, the dEQP rebuild (Task 3 of slice 3's path) and dEQP on Firefox with `--stack kgpu`:
  - `functional.shader_api`
  - `functional.negative_api.shader`
  - `functional.attribute_location` (the info and query parts; rendering parts crash at draw stubs by design)
  - `functional.uniform_api.info_query`
  - `functional.state_query.shader`
  - rerun `functional.state_query` and `functional.negative_api.state` as wholes

  Expected: no Fail. Crashes only in draw or `glUniform*` stubs. Record the results in `docs/graphics/kgpu-conformance.md`.
- [ ] **Step 5: Commit** `GPU: Implement the GLES2 shader and program API`.

### Task 6: Slice validation and docs

- [ ] **Step 1: Run** all of these:
  - the full corpus and the oracle;
  - `cargo test -p kandelo-glsl -p kandelo-gl -p kgpu-stream -p kandelo-gpu-executor --target aarch64-apple-darwin`;
  - `cd host && npx vitest run test/kgpu-*.test.ts`;
  - the Task 5 dEQP families on Firefox, WebKit and Chromium, one engine at a time;
  - `scripts/check-abi-version.sh`.
- [ ] **Step 2: Docs.**
  - `docs/architecture.md`, kgpu section: the front end's structure, where decisions live, the corpus and oracle tests, the size cost.
  - `docs/plans/2026-11-27-rust-gpu-driver-design.md`, Delivery slices: record E1 (the 4a/4b split) and E2 (writing our own front end).
  - `docs/graphics/kgpu-conformance.md`: counts per family and engine, and corpus agreement.
- [ ] **Step 3: Commit** `Docs: Record the kgpu GLSL front end and program API`.
