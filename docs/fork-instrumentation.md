# Fork Instrumentation

`wasm-fork-instrument` is an in-tree Rust tool that rewrites wasm user-program
binaries with save/restore machinery so POSIX `fork()` works. The tool source
lives at [`crates/fork-instrument/`](../crates/fork-instrument/).
Build scripts and tests should invoke
[`scripts/run-wasm-fork-instrument.sh`](../scripts/run-wasm-fork-instrument.sh),
which uses `tools/bin/wasm-fork-instrument` when present and otherwise builds
the tool from Cargo on demand. Every build script that targets a fork-using
program invokes the tool after linking. Asyncify is not an active implementation
path: do not use `wasm-opt --asyncify`, do not accept `asyncify_*` exports, and
do not add Asyncify compatibility fallbacks. This document is the
living reference for the tool's behavior, exported ABI, and save-buffer format.
Some conservative-GC package builds run an additional local-root visibility
pass before fork instrumentation. That pass is not part of the fork ABI; see
[`crates/wasm-local-root-spill/README.md`](../crates/wasm-local-root-spill/README.md)
for its Ruby-focused rationale, risk profile, and extension limits.

The tool also lowers guest-local continuations when a linked input carries
private `__kandelo_local_continuation_*` exports. Those exports identify
the dispatcher, suspend function, and guest-owned frame providers. The tool
consumes the exports, lowers suspension up to the dispatcher, and restores
the selected linear stack pointer on resume.

One transform serves fork and continuations. A program that can fork is
instrumented once, for both together. A pre-pass rewrites the provider's trapping placeholders into ordinary code:
`dispatch_v2` becomes the stack switch described below and calls a private
`enter_v3(record, entry, argument, resume)` that runs the entry, and the
typed tables that hold references saved by a suspended continuation are
added, with their codecs, as module tables and globals. The fork pass then
instruments the union of the fork and suspend closures. A capture-kind
global, set by the controls that start an unwind or rewind, sends saved
frames to the host's fork transport or to the provider. The call from
`dispatch_v2` to `enter_v3` is where a local capture stops; a fork capture
continues through it. It sets the shadow-stack window's base to zero, which
means no window, because the frames that remain are on another stack; the
rewind restores the window. So `fork()` inside a running continuation saves
the dispatcher like any other frame, and the forked child can suspend and
resume that continuation again. Fork copies the reference tables, so a child
can resume a continuation that was suspended holding a reference. Those
tables are private to their instance: unlike the program's own tables, a
change to one is not published to the process's other threads, whose
instances allocate their own slots. When a fork sink (see
[Fork sinks](#fork-sinks-and-compiler-facts)) lies on a continuation's
stack, the fork closure is not pruned to sinks, because a continuation
running there can still suspend to a dispatcher above the sink.

A program that uses continuations but does not import the fork entry
(`kernel.kernel_fork`) or map side modules takes the same path without the
fork parts (`streaming/pipeline/continuations.rs`). Only its suspend closure
is instrumented. It gets none of the fork controls, imports or metadata, and
no module state, reference recipes or thread entries, because those copy an
instance into a child or keep threads' tables alike when one loads a
library. Saved frames go straight to the provider, and the exception that
ends a capture has a tag of the module's own. Neither stack-switch function
saves a frame, so the outermost saved frame is the entry's, or none when the
entry suspends in a tail call. A program that maps side modules but cannot
fork keeps the fork parts, because its threads need them.

The package installer and links inside Kandelo instrument a program for its
continuations even when it can do neither. A side module that
carries the provider is refused: each of its instances would need its own
provider state, and a suspend could cross modules that do not share it. Link
the provider into the main program only.

Compiler facts and source offsets describe the original input and are
discarded by the pre-pass.

The wasm32 SDK continuation provider supplies the active record through
pthread TLS and owns the saved activation payloads in guest memory. The
instrumenter generates the shadow stack switch, private exception delimiter,
resume table, and typed reference tables. The switch follows the SDK's
shadow-stack window protocol ([sdk-guide.md](sdk-guide.md#why-an-8-mib-main-thread-stack)):
the provider's `dispatch_v2` receives the continuation's stack bounds, and
the dispatcher narrows `[__stack_limit, __stack_base]` to that stack before
the first pointer assignment onto it, then restores the caller's window
before the caller's pointer on every exit. The SDK driver leaves a module
that carries these exports unoptimized, as it does a fork-capable one, so
Binaryen cannot inline a trapping placeholder before the instrumenter
replaces it. A suspended continuation can be
resumed by its originating pthread. The caller owns the shadow stack and can
visit conservative root ranges while the owner is quiescent. A different
pthread has its own Wasm instance and reference tables. See
[`sdk/kandelo/continuation`](../sdk/kandelo/continuation) for the provider, a
Rust static library that C and D programs link through `continuation.h`, and
its C pthread and fork fixture, which `host/test/local-continuation.test.ts`
builds and runs.

The provider and the instrumenter share a fixed contract, versioned by the
`dispatch_v2` link symbol: the capture record starts with a 16-byte prefix
holding the active frame pointer at offset 0 and the saved stack pointer at
offset 8 (a compile-time assertion in the provider checks this); the first word
of every saved frame is the zero-based activation ordinal; and
`resume_peek` returns that ordinal plus one, or 0 when no frame remains.
Changing any of these requires a new dispatch symbol version. The tool
refuses a provider whose link symbols have other signatures, naming the
symbol, and refuses an input that already exports `enter_v3` or the
generated reference codecs. Saved local frames live in guest memory, which
fork copies like any other memory, so the host's fork contract is unchanged.

For motivation, tradeoffs, and the rollout plan that led here, read
[`plans/2026-04-20-fork-instrumentation-design.md`](plans/2026-04-20-fork-instrumentation-design.md);
for the post-rollout switch-dispatch redesign and non-fork-path-call gating
that fix the kernel-side-effect re-fire bug, read
[`plans/2026-04-22-fork-instrument-switch-dispatch-redesign.md`](plans/2026-04-22-fork-instrument-switch-dispatch-redesign.md).
ABI version: `ABI_VERSION` in
[`crates/program-abi/src/lib.rs`](../crates/program-abi/src/lib.rs) — see
[abi-versioning.md](abi-versioning.md) for the policy.

## Policy

**Upgrade warning:** the instrumentation contract is versioned but is not yet
stable across Kandelo releases. User-built forking programs cannot currently
be upgraded automatically and may require rebuilding with the current SDK.
Incompatible programs are refused before execution; their files are preserved.
Packaged programs need compatible prebuilt replacements. Automatic on-demand
instrumentation and protected-original retention are a future stage, described
in [staged fork compatibility](persistent-program-compatibility.md#staged-fork-compatibility).

The instrumenter reads program artifact constants and types from the
dependency-free `wasm-posix-program-abi` crate. `wasm-posix-shared` re-exports
those declarations for the kernel, host generators, and other Rust consumers.
The tool's source closure therefore follows program contracts without hashing
shared kernel-host-only metadata into every instrumented package's cache key.

- `wasm-fork-instrument` is mandatory for any program that performs `fork()` or
  fork-like operations. That includes `fork()`, `vfork()`, `_Fork()`, shell
  pipelines, command substitution, `system()`, `popen()`, and fork-backed helper
  processes.
- Missing instrumentation is a build/runtime error, not an optional feature
  loss. A fork-using program without complete `wpk_fork_*` exports cannot
  resume the child at the fork call site.
- The SDK runs the instrumenter where nothing else would. A link inside
  Kandelo, or one the build machine runs for a guest (SDK tool delegation),
  instruments a fork-capable executable with the CLI's defaults through the
  same library pipeline (`fork_instrument::pipeline`), so its output is the
  bytes `wasm-fork-instrument` would write. The build machine's own links
  leave instrumentation to `install_local_binary`. See
  [Where instrumentation runs](sdk-guide.md#where-instrumentation-runs).
- Every value needed after replay must be either activation-owned bytes in the
  linked continuation or the output of a versioned deterministic
  reconstruction recipe in the fresh child. Module globals and tables are
  instance state, not evidence that a value survived `fork()`.
- ABI 43 fork artifacts must carry the activation-state-safe capability. The
  capability means that activation references, exceptions, mutable reference
  globals, and mutable table state have versioned reconstruction owners. An
  incomplete, malformed, or old-ABI ownership contract fails during
  instrumentation or pre-launch artifact validation; it must not become a
  child-only trap.
- Binaries exporting legacy `asyncify_*` symbols are stale and must be rebuilt.
  Do not add host support for them.
- Do not keep compiler/linker flags solely for the retired legacy path. The
  fork instrumenter does not require preserved function names or onlylists; if
  a build keeps debug-info flags, it should be for a current diagnostic reason.
- On Unix hosts, the CLI preserves the input Wasm file's permission mode on
  pathname output, including when `--output` names the input file. Package build
  scripts can therefore instrument installed executables in place without
  making them non-executable.

## Native instrumentation

`fork_instrument::streaming` provides an original-binary scanner, a compact
conservative call-closure resolver, definition-only compiler-fact binding,
Kandelo-owned typed function IR, and a writer-based remapping emitter.
The scanner validates one function at a time and preserves original operator
byte offsets. It retains shared validator header resources so a body provider
can load any original function directly by its byte range for fixed-point
analysis, without decoding preceding bodies or retaining an instruction cache.
The native IR borrows wasmparser operators, resolves symbolic
control regions/exception arms and captures validator-typed call stacks,
operand heights and operator arities.
Reference liveness and definitely-null analysis run on one original function
before synthetic dispatch locals exist, with explicit state/work/output
budgets. The emitter visits
every body, including bodies outside a fork closure, and spools code and
data sections to private temporary files. Its default limits are 32 MiB per
source/emitted function and 1 GiB per buffered metadata section, such as the
function names, which exceed 64 MiB in LLVM's libMLIR; these are emitter
buffer limits, not a process-memory guarantee. Compiler-fact text is
read as bounded lines across concatenated plain/compressed custom sections;
compressed objects are not materialized in full. Defaults are 1 MiB per line,
512 MiB decoded per object and 16 GiB decoded total. Definition-only binding
does not validate call-site type facts.

`fork_resume::validate::ModuleValidator` keeps a module's exports from
wasmparser's validator, which refuses exports whose types add up to over a
million: it counts them to bound the cost of comparing component types, which
a module has none of, and LLVM's libMLIR exceeds it. The scanner checks the
exports itself, and allows a million, as engines do.

Helper function/type declarations can be frozen before emission; their bodies
are generated and spooled one at a time. The source table barrier and segment
drop rewrites also have a native implementation: they consume frozen hook
indices and visit all functions, without filtering by fork activation.
For pthread replicas, the bootstrap also invokes wasm-ld's instance-local PIC
address initializer when its complete body can be proven to assign only local
scalar globals from immutable imported `env.__memory_base`/`env.__table_base`
addresses plus constants. Recognition requires the first direct call in the
original start body and does not depend on function names. It rejects memory
writes, calls, control flow, imported/shared-global writes and other effects.
The original helper body is retained. Shared data, relocations, constructors
and arbitrary original-start effects are not replayed. Fork restoration keeps
its captured globals and does not run this pthread-only initializer. This is a
producer correction with unchanged bootstrap signatures and saved-state layout;
existing binaries remain valid, while affected side modules need re-preparation.
The source hook also composes with already-lowered indirect transports: it
preserves the selected direct/tail route and reconciles its physical table
before invocation. A separate guard lookup supports generated call sites.
Native sparse-table ownership and runtime hooks now supply those frozen indices,
as described below. `NativePipeline` and `native::instrument` compose these
components into the default complete transform described later in this section.
Validator-canonical concrete heap identities are resolved to source type
indices before output remapping; they are never encoded as binary indices.

Library consumers that already have a guest side module can use
`native::instrument_side_module_with_storage` to supply an invocation-owned
`artifact_io::SpoolStorage`. The input must contain `dylink.0`. This entry
uses the existing complete side-module transform, feature declaration and
validation; both intermediate artifacts and every code/data section spool
use the supplied owner. It does not run main-program facts analysis or
generate optional source maps. Existing library and CLI entries retain their
temporary-file storage and analysis policy.

`SpoolStorage` is an unsafe implementation contract: each file must be fresh,
empty, seekable and exclusively owned, with no externally writable alias.
On Unix the file must have no public pathname. Freezing an artifact maps its
completed bytes read-only and closes the last writable handle. Kandelo's
`MemfdSpoolStorage` uses the existing libc `memfd_create` with close-on-exec;
it does not require a writable directory or change `TMPDIR`. This storage
entry alone does not supply a C ABI, qualify guest dynamic loading, or
establish working FFI adapters.

`kandelo-ffi-adapter` includes `fork-instrument-capi` through its Rust library
dependency and installs `kandelo_fork_instrument.h`. There is no separate unused
instrumenter-library package/archive build. Its synchronous C entry takes
immutable input, an output-byte budget and a private-file factory/context.
The factory transfers each descriptor exclusively to Rust and is never
retained. An opaque result owns either the mapped output or a NUL-terminated
error. Accessors borrow those bytes; the matching release function frees the
result through the same Rust allocator. C must not copy or free its internals.
The C boundary does not invoke the instrumenter CLI or an optimizer process.
Ordinary input, storage and transform failures return status plus an error
result. Unwind-enabled Rust builds catch transform panics at this boundary;
the current Kandelo target uses `panic=abort`, so unexpected Rust panics and
OOM remain fatal. Guest failure/resource qualification is still required;
building this library does not qualify FFI generation, loading or Node startup.

`kandelo-ffi-adapter` is the separate target emitter that consumes this C
boundary as a Rust library dependency, so its static artifact includes one
instrumenter/Rust allocator closure. Its C entry emits a typed call, callback
or callback-slot reservation module and then runs the original complete side
transform. It does not copy fork metadata or offer raw generated bytes to the
guest loader. Call adapters receive the target and argument/result pointers at
each invocation; callback adapters embed one live native closure identity and
call the guest's native dispatch function synchronously.

The reservation module addresses libffi's requirement to return a callback
address before receiving its signature. It reserves a normal loader table
coordinate; a later ordinary Wasm table write installs the typed function at
that coordinate. Both reservation and callback module/fd owners must remain
live until defined teardown. There is no fixed callback pool or retained
pointer to the caller's code-output variable. The portable libffi C backend
must still connect these owners, cache signatures and qualify normal loader,
fork/thread, permission and retirement behavior. Host code-generator fixtures
use explicit test imports and are not guest-loader or Node acceptance.

`facts::call_facts_from_scan` now uses `facts::storage::FactsStore`: interned
names, binding, call-site, conversion, slot-flow and resolved-target relations
live in a private temporary SQLite database. It preserves the established
signature-agreement fallback, ambiguous-definition unions, callback registry,
cleanup and longjmp-facts policies. Planning is bound to the exact original
module before lowering. The store exposes one target group at a time for the
native sink planner. The compatibility `CallFacts` projection has
a separate resident metadata budget and fails instead of collecting an
unbounded target matrix.
Conservative indirect-call groups share the signature/table index and unknown
function memberships; they do not copy the same possible targets for every
caller. Known typed refinements remain separate, and a filtered view exposes
the original target-group API.
Return-flow queries start from each function's small visited-slot set so the
planner does not rescan all module call sites for every function.

Conversion and slot-origin reachability use packed graphs within the resident
metadata allowance. The solver visits strongly connected components in
dependency order and shares equal sets. Cast reach is recorded once per
distinct type set, and convergence compares the per-function group IDs and
the start-name set. Slot origins are propagated only to components that can
reach a read. The read-back queries share each read slot's origin set, and
slot aliases are interned once per type and parameter. If the graph or
unique sets exceed the resident allowance, the same reachability relations
are computed by file-backed recursive SQL.

Default storage budgets are a 32 MiB page-cache target for each main/temp
schema, 1 MiB name cache,
4 MiB shared target-list cache,
128 MiB resident metadata/projection budget, 8 GiB maximum main database size
and one quadrillion estimated work steps. Work includes SQLite VM instructions
and minimum batch charges for short queries; it is a generous sanity check.
With `WPK_FORK_PROGRESS=1`, stage diagnostics report database bytes and work
counts without scanning relations. Query temporaries use files; their disk
space is additional to the main database limit. SQLite's page cache is a
[suggested limit](https://www.sqlite.org/pragma.html#pragma_cache_size), not a
hard process-memory ceiling. Row/work/disk failures are explicit, the private
store is discarded on failed construction, without selecting another instrumentation backend. Physical-footprint guards remain a separate validation layer.
The private SQLite connection retains its exclusive file lock between
queries, avoiding repeated filesystem lock checks. Program metadata and
parameter recording batch their writes within each private phase transaction;
the configured page caches still spill dirty pages. Ready flags prevent using
incomplete parameter proofs after failure. Frozen plans compare content hashes
against the original scan; its immutable source fingerprint is computed once
and reused, without retaining decoded function bodies.

The target-list cache holds only full-signature or unknown-only memberships;
caller eligibility is checked before reuse, and typed refinements remain
caller-specific. It stores no return/exception summaries or function IR.
Setting its allowance to zero disables it. Oversized entries and eviction
fall back to disk lookups; they do not reject input. Reanalysis clears it.

`streaming::sink` now includes a function-local abstract interpreter and
disk-backed module metadata. The interpreter models normal/child control,
recorded post-call states, injected child results, modern/legacy handlers,
integer values and shadow-stack slots. Its environment supplies call effects
and target refinements. A normal return/throw workqueue loads and discards one
body per evaluation and borrows the summary array instead of cloning it;
the policy interpreter and child-continuation planner use this driver.
Fixed regression fixtures check results and original call coordinates. Unsupported
operators are explicit and cannot prove a boundary. Default limits are
4,294,967,295 abstract state values, one trillion work units, 16,384 nested control
regions, 4,096 frame slots and 1,048,576 memberships in distinct retained
call-target sets per body. Slots beyond the frame limit are not tracked: a load
from one is an unknown value, which is always safe. Exceeding another limit
stops the transform. Equal sorted sets share storage across call sites;
each site's union remains independent when later interpretation adds targets.
Superseded sets are released when no site uses them.
The metadata program reuses frozen table and reference membership groups
across callers. It uses up to 2 MiB of its remaining header allowance.
Caller-specific policy and return or throw effects are evaluated separately.
The child fixed point reads call sites in source order and reuses effects
for equal target groups within one caller evaluation. It also retains up to
2 MiB of large reaching target groups across callers. Each revisit uses the
current child summaries with the same ordered target membership.
The sink interpreter also memoizes indirect/reference target selection under
its frozen policy with a 2 MiB estimated payload allowance. Keys include the
original call point, invocation, selector and tail-call status. Eviction or an
oversized group returns to database queries; a zero allowance disables the
cache. Return/throw effects are always read from current summaries, and
specialized effects expire at each root evaluation while normal summaries are
changing. After that fixed point, a private interpreter session owns the
immutable summary vector and reuses specialized effects within an allowance
that scales with original code size: four times the function-body bytes,
with a 16 MiB floor and 64 MiB cap. Data, debug and compiler-fact sections do
not increase this allowance. It allocates entries on demand rather than
reserving the maximum. `InterpreterLimits::specialization_cache_bytes` uses
`None` for this automatic policy; `Some(bytes)` overrides it and `Some(0)`
disables reuse. Keys also distinguish recursion depth. A newly escaped frame
invalidates these effects and any pending insertions; a subtree that declined
optional specialization for lack of work is not saved across roots. No session
can rebind its summaries. Target-selection entries contain no function IR.

A separate 8 MiB estimated payload cache reuses original decoded bodies for
small specialized callees. It counts vector capacities, nested call/control
metadata and operator-owned buffers, including exception/resume tables.
FIFO eviction drops the cache ownership while active interpreters retain
safe shared borrows. Zero disables reuse; an oversized body is decoded and
used transiently. Ordinary normal-summary and emission bodies still load
serially. Cache storage stays independent of total module instruction count.
Normal summaries start with direct callees before callers using only compact
source headers; cyclic and indirect dependencies retain the existing workqueue.
Common operand groups stay inline, and nonloop control transfers move their
state instead of copying it. Dead normal suffixes stop only when no later
injected landing can revive them. Active label joins use a nesting stack,
and a label's first incoming branch transfers its owned state. Target-table
writes batch across the private recording phase while dirty pages still spill.

The repository's host-tool builder uses Cargo's `instrumenter` profile
(`opt-level=3` for the tool and its host dependencies) for the native pipeline.
The guest kernel retains the size-optimized `release` profile. Direct manual
`cargo build --release` uses that size profile; use
`scripts/build-fork-instrument-tool.sh` to build and install the normal host tool.
Opt-in `WPK_FORK_PROGRESS=1` diagnostics report specialization-cache hits,
misses, FIFO evictions and peak estimated payload separately for each policy
session. `scripts/profile-fork-instrument-cache.py` compares explicit budgets
using fresh complete transforms, separate diagnostic runs and independent
artifact checks. Its timings exclude Binaryen and guest execution.

The state limit reserves a conservative bound for structured-control scratch
and recorded states before evaluation; it is not a physical-memory ceiling.
It is deliberately a generous sanity check: the estimate reserves the full
frame-slot allowance at every active control level, even for a function that
only writes one slot. Normal memory savings come from retaining one function
and its active control states, then discarding them. Explicit smaller budgets
remain available to library callers and resource-failure tests. The sink
evaluator walks deep structured control with an explicit stack of suspended
regions and instruction runs, not by recursion, so its call depth does not grow
with nesting. LLVM nests thousands of switch labels in ordinary functions, and
inside Kandelo the engine's own call stack cannot grow with the linear-memory
stack: a recursive walk exhausted WebKit's while preparing an ordinary Rust
test binary (see
[engine call-stack exhaustion](future-improvements.md#engine-call-stack-exhaustion-is-still-uncatchable)).
A 2,000-level fixture runs with precise frame tracking on a 256 KiB calling
thread stack.
Work includes state copies and fixed-point revisits; its default is a generous
runaway-analysis check. Aggregate passes allow sixteen trillion units, leaving
room for nested specialization while a caller's allowance is reserved. Work
is counted in 64 bits, so both allowances are the same on every host: the
wasm32 instrumenter inside `kandelo-cc` in the guest allows as much as a
64-bit build. Increasing them allocates no memory.
Set `WPK_FORK_PROGRESS=1` for native phase timings and periodic analysis-function
counters on stderr. Local work-limit errors include the original function and
the requested, remaining and allowed work.
Other native passes share the generous local/module work ceilings. Pipeline
and activation catalogs allow a 1 GiB metadata estimate; their actual storage
grows with entries, and individual body buffers retain separate bounds.
Unused trailing local declarations are omitted from abstract states while
referenced locals keep their original coordinates. Delegation and nested
mixed modern/legacy handlers remain explicitly unsupported by this analysis
until semantic normalization is integrated; they cannot prove a sink.

Sink metadata keeps compact function/global headers resident and caller,
table-member and constant-slot relations on disk, using the same private
storage budgets as compiler facts. Recorded target memberships are stored once
per exact sorted group, with original call sites referring to that group.
Digests narrow group lookups; exact membership comparison decides equality.
Fork closure visits function and group vertices separately, and dependency
queries project shared groups instead of retaining an expanded edge matrix.
`FactsStore::empty` creates planning storage
without claiming a compiler-facts solution. Reference-call dependencies are
included when finding callers to revisit, including declared function-subtype
chains. References in table/global initializers remain visible to dispatch.
Unknown reference imports and element expressions retain an external-call
possibility; the sink planner seeds that external vertex even when no dlopen
import is present. Element expressions containing null slots disable
constant-slot refinement rather than shifting later functions into those
slots. These analysis APIs do not certify a complete fork-instrumented module;
the full transform validates and certifies their emitted result.

Parameter-target proofs record direct-call arguments to disk in a separate
serial pass, then resolve forwarding chains/cycles with recursive disk sets.
They do not recursively load caller IR. Unknown values, escaping functions
and unsupported callers retain signature fallback; proved missing table slots
produce an empty target set. Calls may throw during the recording pass so
handler registrations are included. Escaping shadow-stack frames are repeated
without slot tracking. No literal-slot proof is attempted when table slots are
mutable or unknown.

`PolicyPlan` adds checked libc callback registries, cancellation cuts, signal
dispatch policy, per-caller cleanup sets and sparse setjmp/longjmp buffer
masks. Cleanup retains the original caller identity. Unknown atexit slots
retain signature fallback; unknown side calls retain generic exception
possibilities. Signal gate mode records required runtime guards; this library
analysis does not emit those guards itself. `SinkInterpreter` connects these
policies to the normal-summary driver and local evaluator. Small-callee
specialization is limited to depth three and never specializes an unresolved
side-module call. Its bounded cache uses the context and automatic sizing
policy described above.

`plan_sinks` resolves original call-site targets into indexed disk relations,
computes the reverse fork closure, probes exception-handler landings, and
solves child return/throw and boundary fixed points. Only compact per-function
summaries/masks and the current body's target/injection sets stay resident.
Vfork mode is checked independently of literal-table parameter refinement.
Paths through unresolved external dispatch remain open, and results intersect
the conservative activation/control closure. Signal gate requirements are
returned explicitly for later runtime generation. Resource exhaustion returns
an error without a partial plan; unsupported analysis scope returns `None`,
requiring the conservative closure. Raw legacy loader/longjmp imports, missing
dynamic-link facts, oversized tag masks and unsupported body operations cannot
produce a sink proof. Such inputs still require conservative closure planning;
generated loader callbacks do not acquire original compiler facts. The native
production backend composes this planner with the helper and emission passes
described below.

`FrozenImports` freezes added runtime imports and optional conversions of
original function imports into local helpers. Retained function imports
compact after explicit removals; imported tables, memories, globals and tags
retain their indices. Definitions shift by the resulting import delta.
Reencoding applies the mapping to instructions, names, start, exports,
initializers and segments. Descriptors use final output type/heap indices.
Removed imports must resolve to declared helpers with the same original
function types; mismatches fail before writing the module header. Import and
local declaration layouts include these mappings in their source binding.
The writer inserts absent sections in canonical order and emits one source
or helper body at a time.

`LegacyLoaderPlan` replaces historical `env.__wasm_dlopen` imports with local
staged adapters while preserving every original function identity. It accepts
the existing two-, four- and five-argument integer/pointer shapes, including
mixed widths. Canonically equivalent staged imports are reused. Missing name
ranges and flags keep their historical defaults; empty four/five-argument
ranges select main-program lookup. The adapter calls prepare and tail-calls a
shared scalar driver, removing dead byte/name pointer parameters before guest
initializers or deferred-signal checkpoints can fork. The canonical function
table can be table32 or table64. As in the old transform, an absent canonical
table gets an unexported fallback, and prepare/next reports that unavailable
linker contract before an initializer can use it.

`NativeLoaderActivation` captures the generated driver using a small validated
source domain of its own. Original functions keep their exact input bytes and
compiler-fact coordinates. The fixed-size driver body is regenerated, planned
and emitted separately with the normal continuation machinery. Its only user
locals are the i32 transaction token and entry; its frame is 24 bytes on both
pointer widths. All three checkpoint sites and the indirect initializer call
use frozen transports. The initializer transport reconciles the process table
on normal dispatch, after resume routing; a private replay does not reconcile
it. In replay output the generated driver
gets a resume catalog entry after the original activation entries. In
on-demand output it gets a resume map entry instead, at that same ordinal, so
a fork inside an initializer of a program that imports the historical
`__wasm_dlopen` resumes the driver through generated code like any other
frame; the driver is emitted as a helper body, and helper bodies are placed
for the resume map as source bodies are. Callers must seed the
original loader imports and enable conservative external dispatch in the
original closure, then include this generated activation in resume planning.
Raw protocol emission alone does not claim fork capability.

Standalone fixtures check staged call order, argument defaults, main/failure
paths, checkpoint counts and function-reference identity. Linked fixtures
execute initializer and all three checkpoint fork sites, fresh-instance replay
and allocation failure at each captured frame. They cover both memory/table
widths, all three historical argument counts and shared/inline scalar codecs.
Replay does not repeat prepare, next or commit work. The original caller retains
its live reference while the driver has no reference vector.

`ModuleDeclarationBuilder` reserves final indices for appended local tables,
memories, tags, globals and element segments, plus new exports. It rejects
duplicate exports and bounds declaration metadata. Frozen catalogs bind both
the original input and the import layout; a mismatched layout fails before
output begins. The writer appends existing sections or inserts absent ones
in canonical order. Passes may extend a catalog during planning and combine
helper type/function catalogs, then freeze them before serial emission. Large
data payloads remain on the writer/spool path.

`NativeRuntime` now generates the seven linked-runtime control exports and
four private globals, along with frame, resume-table, private-tag and reference
codec imports. It lays out the source module's mutable scalar snapshot prefix
in declaration order, skips reference globals and the child-owned
`env.__channel_base` binding, and emits one control body at a time. Pointer
width follows the original primary memory. A memoryless module can instead
reserve an explicit process-memory import before providers are planned; runtime
controls, GC and exception exchanges then share that frozen binding and pointer
width. Changed bindings reject before emission. All source memory/global uses
are remapped after added imports. End controls call the optional codec cleanup,
release the buffer alias, then publish NORMAL. Typed local codec providers may
be supplied as already planned final-index overrides or reserved helper
ordinals relative to the frozen function base. Conflicting overrides and
index overflow fail during planning; no placeholder codec imports are needed.
These controls have fixed layout/import-signature expectations and wasm32/wasm64
Node execution tests for capture, rewind and abort. A composed native fixture also
executes table/drop tracking outside the fork closure.

These runtime controls alone do not install the continuation, reference or
module-state components and do not certify an artifact. Emitting these controls
alone produces no fork capability marker and is not a complete
fork-instrumented program. No browser, ABI integration
or end-to-end memory claim follows from these component tests.

`NativeExceptionCodec` now plans and serially emits the owning module's eight
exact-tag exception helpers. It uses the original process memory for bounded
transaction exchange ranges, keeps `exnref` values in private Wasm tables, and
crosses the JavaScript broker boundary with scalar IDs. Encoding claims recipe
identity before recursive payload encoding. Decoding releases exchange memory
before decoding child recipes and caches reconstructed exceptions by shared
recipe ID. Tag handlers pool typed locals across layouts, so repeated static
tag signatures do not multiply physical helper locals. Planning, import
reservation, signature interning, encoding and decoding are separate modules.

The exception descriptor records scalar, reference and vector layouts. Node
fixtures cover both memory widths, exact local tags in fresh instances,
scalar/vector bits, recursively nested exceptions, alias identity, brokered
values, ingress, cache cleanup, invalid IDs and disjoint transaction scratch.
Budget tests reject metadata, work and output exhaustion; 256 repeated tag
signatures keep the same physical local count. These providers compose with
activation frame vectors, GC recipes and bootstrap in the complete pipeline.
Provider metadata alone certifies no artifact.

`NativeGcPlan` discovers aggregate layouts and constructor provenance before
runtime helpers are declared. It records aligned scalar fields, reference
ordinals, immutable allocation dependencies, mutable non-null GC seed inputs,
subtype dispatch order and all required array constructor variants. Discovery
visits retained original instructions one function at a time, including code
outside the fork closure. Repeated sites share a catalog entry. Separate
metadata, work and function-IR limits fail explicitly before unbounded growth.
Inheritance depths are memoized with an iterative walk.

The GC catalog uses validated Wasm type identity, with frozen output indices
for payload types. Equivalent recursive source types share a layout; distinct
runtime types remain distinct. A Node fixture checks that `ref.test` has the
same result before and after native round trip. Metadata tests cover every
array constructor, constructor sites outside fork, source retention, field/seed
ownership and resource failures; 10,000 repeated sites retain two layouts
within an 8 KiB catalog budget. These planning limits are separate from
measured process memory.

`GcConstructorPlan` reserves typed wrapper declarations and provenance imports
before indices freeze. `FrozenGcConstructors` rewrites original constructor
sites without changing their coordinates, including sites outside fork. Each
wrapper evaluates the original allocation first, then records scalar operand
bits and required reference seeds through the existing host protocol. Trapping
allocations publish no provenance. Packed/vector operands, data/element ranges,
empty non-null arrays and seeds separated by scalar fields are covered by Node
execution on both memory widths. Operand effects run
once in source order, and the transit slot is cleared after publication.
Catalogs reject source/type-mapping mismatches and enforce metadata, work,
signature and output limits. GC and exception catalogs share the immutable
activation import.

`GcCodecPlan` freezes nine core GC helper declarations plus private typed seed
functions. `NativeGcCodec` emits probing, graph encoding, cached decoding,
externref bridges, allocation and filling one body at a time. Encoding publishes
identity before recursive edges and gives each recursive activation a separate
exchange-memory reservation. Allocation installs mutable shells before filling
their edges; immutable and non-defaultable constructors consume their recorded
inputs. Replayed values register constructor provenance for a subsequent fork.
Private function and exception seeds inhabit mutable non-null fields until
filling replaces them. Concrete function seeds retain the original nominal
function type. Added seeds and tags stay outside original source catalogs.

Native output executes standalone Node assertions on both memory widths. They cover self-cycles, mutual GC/exception cycles,
constructor seeds that differ from final fields, function/externref identities,
signed i31 values, packed/scalar/vector bits, every array constructor variant,
empty typed arrays and child-to-grandchild reconstruction. Successful helpers
release every exchange range, and unknown allocation/fill routes trap. Planning
and emission enforce metadata, work and output limits. The complex helpers
retain nine scalar/pointer locals with either one or 256 distinct GC layouts;
they narrow references at use rather than allocating a local for every type.
This validates provider components, not a complete native fork artifact,
production bootstrap, browser behavior or end-to-end memory improvement.

`ModuleBootstrapPlan` discovers active segment schedules without copying data
payloads. Active element segments that list functions by index stay active:
instantiation fills the tables, which each phase would otherwise do first, and
V8 then makes function objects only for the slots a program uses. Segments of
expressions are converted, because a fork takes the identity of the objects
they create from the live segment. `FrozenModuleBootstrap` freezes three
initialization phases. Parent
bootstrap applies elements, then data, then the original start, once. Thread
bootstrap applies local table baselines and consumes converted active segments
without copying data or calling start. Fork restore applies only table baselines
after globals have been restored; it keeps constructor segments physically live
until the later module-state finish phase. Offset expressions become immutable
globals, preserving the VM's extended-constant evaluation. Logical initial drop
flags still describe the original active, passive and declared segments.

The bounded writer can defer original initialization: active data segments and
element segments of expressions become passive at their original indices, the original start moves to its explicit
helper, and a missing data-count section is inserted before code. Data payloads
continue through the disk spool. Node tests cover memory32/table32 and
memory64/table64, overlapping initializer order, empty segments, extended
constant offsets, shifted local indices and copied-memory preservation. Parent, thread and segment lifetime checks also execute the original module. Metadata/work/output failures reject
explicitly.

`NativeRootState` composes original global roots with these bootstrap phases.
Its catalog exports every original global with its original one-based owner
ordinal, excluding all generated controls and provider storage. Save records
cover mutable locals and imported globals, except the child-owned
`env.__channel_base`. Immutable local globals are not snapshot roots. Imported
global descriptors retain the existing format, including repeated module/name
imports with distinct original owners. Restore changes mutable globals only.
Scalar/vector bits retain the existing record layout; reference records carry
recipe IDs decoded and narrowed inside Wasm by the real typed providers.

Source drops update compact logical bitmaps after their instructions succeed.
Restore applies global roots and the bootstrap table baseline, while finish
reinstates saved segment drops after graph reconstruction. Exact-byte bitmap
loads avoid reading allocator padding at the end of memory. Each root helper
uses one reusable payload-pointer local, independently of the number of roots.
Metadata, work, output and optional source-hook maps have explicit limits.

Node fixtures check fresh-instance replay and fixed imported-global descriptor
expectations on both memory widths. They cover scalar/vector
bits, function/externref identities, typed and abstract aliases, self-cycles,
mutual GC/exception cycles and arrays reconstructed from parent-dropped data
and element segments. Separate memoryless fixtures execute runtime controls
and scalar/reference replay using planned 32-bit and 64-bit process memories.

`NativeTableState` now supplies the sparse table counterpart. Catalog owners
come only from original tables; generated provider/cache/resume tables are not
captured. Repeated imported table declarations keep distinct descriptor owners,
while the host selects one canonical owner per physical table. Imported tables,
source-mutated tables and the exact dynamic-linker process table synchronize;
read-only local tables use their static baseline without a generation guard.
Imported-table descriptors preserve the existing format.

Save emits the existing 56-byte descriptor and one full single-run record for
each dirty page. The baseline fingerprint remains an opaque 32-byte binding.
Native generation hashes the original executable sections, runtime custom
sections, and original table owner. Names, producer labels, debug sections,
and compiler analysis records are excluded. Restore checks that binding and page
headers, grows with a saved typed entry spanning the old end, decodes entries
inside Wasm and marks restored pages dirty. One nine-local scalar tuple serves
all original tables, including mixed table32/table64 declarations. Planning and
each emitted helper enforce metadata, work and output limits.

Dirty markers cache repeated single-page marks but publish every successful
nonempty mutation. Empty ranges and failed grows abort the writer transaction.
Source traps escaping a mutation still require the host's normal execution
boundary to release active transactions. Guards cache the exact generation
returned by reconciliation, so a concurrent newer publication remains visible
to the next guard.

### Inline table guards

Each pthread Worker instantiates its own copy of every synchronized table,
because Wasm cannot share a table between threads. When one Worker maps a
module, it publishes the new entries and bumps a process-wide generation word
in process memory. Every other Worker must apply that publication before it
calls through an index into the new entries. So before each read of a
synchronized table (`call_indirect`, `return_call_indirect`, `table.get` and
`table.size`), the instrumenter writes this sequence in place
(`InlineTableGuard` in `crates/fork-instrument/src/streaming/state.rs`):

| Instruction | Bytes | Purpose |
|---|---|---|
| `global.get $generation_addr` | 2 | Address of the generation word (immutable i64 global import) |
| `i32.wrap_i64` | 1 | wasm32 only: narrow the address |
| `i64.load offset=0` | 3 | Read the process generation |
| `global.get $last_generation` | 2 | This instance's last applied generation |
| `i64.ne` | 1 | |
| `if` | 2 | Taken only after another Worker published |
| `call $reconcile` | 2 | Host import: apply the publication, return its generation |
| `global.set $last_generation` | 2 | |
| `end` | 1 | |

That is 16 bytes on wasm32 and 15 on wasm64, followed by the original
instruction. The normal case runs one load, one compare and one untaken
branch, with no call.

**The byte counts need small indices.** Wasm encodes every function and global
index as LEB128: an index below 128 takes one byte, below 16,384 two, and so on.
The sequence repeats at every guarded site (about 37,000 in the in-guest
clang), so each extra byte of index costs tens of kilobytes. The layout keeps
all three indices small:

- The slow path calls the host import `__wpk_fork_module_state_table_reconcile`
  directly. Function imports take the lowest indices: source imports first,
  then the instrumenter's appended imports. A generated local helper would sit
  after every source function and usually need three bytes (the in-guest clang
  has about 67,000 functions). In the in-guest clang the import is function 26.
- `$generation_addr` is an appended global import, so its index is the number
  of source global imports plus its position among the appended ones.
- `$last_generation` is a module global. wasm-ld output defines few globals.

A program with enough function imports to push the reconcile import past 127,
or a side module that imports many `GOT.*` globals, gets two-byte indices and
a correspondingly longer guard. It still works. Moving these imports ahead of the source imports
would make the indices one byte in every module, but it would renumber every
source import; the instrumenter does not do that today.

**The load is a plain load.** A Worker can only hold a table index into newly
mapped entries after synchronizing with the Worker that mapped them: through
the loader's process lock, or through the guest's own lock or atomic that
handed the pointer over. The mapping Worker stores the new generation before
that synchronization, so the Wasm memory model guarantees a plain load after it
sees the new value. A stale value is only possible for an index this Worker
could not have obtained without a data race. A plain load also avoids the
acquire barrier an atomic load needs on ARM.

**A guard covers every index the Worker already holds.** After a guard
runs, any table index this Worker obtained earlier names a current entry:
later publications only add entries the Worker has not been handed yet, or
reuse slots of unloaded modules, which a correct program no longer calls.
So in a function that is never resumed mid-body, the instrumenter skips the
guard on a read whose index comes straight from `local.get L` when a guard
has run on every path since `L` was last written
(`crates/fork-instrument/src/streaming/state/guards.rs`). Only a write to `L`
undoes this. Calls, atomics and locks do not, because they cannot change
the value in `L`. A loop that reads a table index from a local it never
writes, such as a `qsort` comparator or a callback parameter, gets one
guard before the loop instead of one per iteration. Pointers loaded from
memory at each use, such as C++ virtual calls and dispatch tables, keep a
guard per call. Functions that can be resumed by fork keep every guard,
since a fork child resumes them past guards that ran in the parent.

Table mutations keep their generated helpers, which take the process writer
lock, mark dirty pages and publish. Generated transports, activation entries
and loader activation still call the out-of-line reconcile helper; they run
far less often than source indirect calls.

`NativeModuleState` composes the full module-state save/restore/finish exports
and the table-only checkpoint exports. Save captures roots and canonical tables;
restore applies globals and each activation's static table baseline; finish
rejects before initialization, applies canonical physical overlays, then restores
segment drops. The process must restore all activation baselines before running
these finish helpers. Provider source identities, bootstrap ownership and
process-memory bindings must agree before composition.

Node assertions run native module-state providers
across all memory32/64, table32/64 and shared/unshared memory combinations. They
cover aliased imports, non-null typed table growth, GC/exception roots,
externrefs, empty and failed mutations, delayed segment drops, malformed baseline
and page records, and a generation publication during reconciliation. Additional
native memoryless fixtures cover both process/table widths; a mixed-width
module checks table32 and table64 in the same helper. These component checks complement process-level cross-worker replay and
artifact validation; provider/activation composition is described below.

`FrameBuilder` now plans one function's activation storage. It keeps parameters
and first-used original locals in lexical order, assigns synthetic value keys,
packs scalar fields after the unchanged 16-byte header, and overlays mutually
exclusive scalar catch payloads. Reference recipes use only header word 12;
values needed by every landing form a stable vector prefix. Non-null temporary
references have nullable local storage and explicit checked reads. Original
unused declarations consume no physical locals in the planned body.

Scalar spills of at least 256 bytes use shadow-stack scratch when the primary
memory and a mutable pointer-width `__stack_pointer` are available. User scalar
fields remain first, and the spill tail stays contiguous for bulk frame I/O.
Scratch values have no physical Wasm locals; one base and one temporary per
scalar type serve their loads/stores. Reserve/release/reseed and bulk save/
restore primitives support both pointer widths. For a frame with scratch, the
native activation wrapper installs cleanup for normal, escaping-exception and
tail exits; modern source
catch landings reseed scratch before entering user handlers. Discover the frame
environment and source type catalog once per module, then discard each local
frame plan.

`NativeCatchPlan` now discovers modern catch selectors and payload types, pools
typed operand scratch across arms, and assigns one shared retained exception
slot when complete recipes are required. Its scalar payloads use the existing
overlaid frame range. `FrameLayout::emit_catch_scalars` saves or restores only
the selected arm, skips selector zero and traps on unknown selectors before
accessing payload memory. Its emitted selection has constant nesting. These
pieces now compose with the native activation wrapper: typed capture blocks
intercept each modern catch arm, publish its exact selector and forward its
original operands. A first private-tag clause shields instrumentation unwind
from user handlers. Replay reconstructs the selected catch inside its original
try; normal results bypass all capture tails. The dispatcher tracks these
added labels when remapping source branches and handler destinations.

A catch selection belongs to one dynamic entry of its try. Re-entering that
try during ordinary execution retires its previous selector and retained
exception recipe; entering a different try preserves the current selection.
This matters for input loops using `setjmp`/`longjmp`: a later fork must resume
the current loop iteration rather than repeatedly replaying an earlier jump.
The frame format and program ABI are unchanged. Rebuild affected prepared
programs with the corrected instrumenter through the normal package build.

Nested re-entry fixtures keep two aliases to each of an outer and inner
exception alive while their tries are re-entered. They capture after a catch,
after ordinary re-entry, and after rethrowing an alias and re-entering again.
Fresh-instance replay and live allocation-failure recovery check the exact
catch selection, alias recipes, vector payloads, externref identity and call
sequence on both pointer widths with shared and inline frame codecs.
Successive fresh child generations also restore and recapture these aliases.

Node component fixtures execute scalar `catch` and `catch_ref` ownership on
both pointer widths, with shared and inline frame codecs, empty or multi-value
try inputs, normal try results, and forks inside the try or after its handlers.
They check exact frame payloads, fresh-instance rewind, live allocation-failure
restart and invalid-selector traps. All cases have independent Wasm validation and execution checks.
Reference, vector and catch-all payloads share bounded temporary storage.

Linked recipe fixtures execute all four modern catch kinds with vector and
externref payloads, user/synthetic exception aliases, private-tag shielding,
fresh-instance rewind, allocation-failure restart and invalid selectors.
They run shared and inline scalar codecs on both pointer widths, with and
without virtual scratch spills. Catch-all fixtures also capture and replay
broker-owned raw values. A shared host fixture implements durable recipe IDs,
disjoint exchange ranges and frame vectors; the real generated Wasm codec
owns exception reconstruction. No JavaScript `exnref` provider substitutes for
it. Scratch release is checked against each activation's entry baseline,
including the restored fork-time stack pointer during replay.

Journal assertions require complete release of activation scratch on normal,
rewind and live-abort exits, including a `catch_all_ref` that rethrows a raw
broker value.

`LegacyHandlerPlan` discovers legacy exception ownership in one original
function. It assigns each attached handler a parent link, resolves named
rethrows and shares typed cleanup targets across repeated branches. Work
and metadata limits cover discovery and ancestor walks. Original operator
coordinates and branch signatures remain unchanged. `NativeLegacyPlan`
adds typed controls and nullable exception locals while the frame is open,
then freezes their block signatures with activation support. Emission
lowers the existing body and handler sequences directly; it does not
construct another instruction tree. Only handlers active at a call add
their exceptions to that call's reference vector. Replay throws the
restored exception before running the try body to re-enter the same arm.

Normal exits, escaping foreign exceptions, branch-table/reference exits
and modern catch jumps release exited handler ownership. Private unwind
preserves it until capture. A rethrow intercepted by an inner catch keeps
the original exception available for later rethrows and forks. Legacy
delegates become modern exception branches to typed forwarding landings
in the original target arm. Foreign forwarding clears exited owners;
private unwind reaches activation capture without clearing them.

Seventeen control fixtures execute original-input baselines, normal runs,
fresh-instance replay and live allocation-failure restart on both pointer
widths and scalar codec policies. They include nested/sibling handlers,
typed inputs, scalar/vector/reference payloads, brokered catch-all values,
reused rethrow contexts, typed exits and delegates to functions, outer
tries, loops, if arms and catch arms. A composed GC fixture also exercises
legacy typed-exception replay with indirect tail transport, module state
and virtual scratch spills. Emitted activation fixtures contain no legacy
exception instructions. The native production pipeline uses this lowering.

`FrameCodecCatalog` interns scalar save/restore recipes before output starts.
It emits each helper serially and shares restores across save-commit policies.
Restore returns at most one value, including an optional catch selector, to
preserve recursion stack budgets. Node fixtures additionally exercise header
preservation, commit ordering, the replay cursor and virtual-spill copying.
Reference helper generation is separate from these scalar codecs. The
continuation components below compose call/region replay dispatch.

Frame planning defaults to 64 MiB of conservatively accounted local metadata,
1,000,000 logical locals and 1,000,000 reference memberships. These limits are
independent of source IR and module helper-catalog limits and are not a physical
process-memory ceiling. IR stack-value limits now include region input stacks;
calls record their current control-frame floor so inner landings do not spill
values owned by their parents. Lexical retention is shared with fact matching
and remains distinct from semantic reachability.

`plan_continuations` now partitions one original function into call and child
region landings. `if` arms and legacy handler bodies have distinct sequence
identities; each fork-bearing sequence stores only its contiguous call range.
An iterative walk propagates these ranges without keeping descendant-call
lists or recursing on source nesting. Normal chunks and replayable argument
suffixes are original instruction spans, not copied instruction vectors.
Call carryovers start at the validator's current control-frame floor; child
region landings own the parent carryovers, block inputs and `if` condition.
Entry parameters use temporary storage set on every region entry.

Argument and region-input plans replay only constants, local reads and the
checked whitelist of non-trapping integer operations. A backwards typed walk
finds the closed suffix without repeatedly simulating overlapping suffixes.
Other values get frame-backed spills, with all call arguments allocated before
all call carryovers. Reference plans combine normal/exception-successor
liveness, direct null restoration, synthetic operands, ancestor region inputs
and every reference parameter needed by the zero-argument resume thunk.
Replayed ancestor reference reads remain activation-owned even if the local
is dead at the original inner call. Defaults add 64 MiB of conservatively
accounted metadata, 1,000,000 value records and 104,857,600 work units per
function, independent of frame, IR and reference-analysis limits.

Fixed regression expectations cover reference liveness, nullability and
original call coordinates. Node fixtures exercise generated capture/reload
operations with compacted user locals, reference identity and both local/scratch
scalar storage on wasm32 and wasm64. Ordinary unreachable calls are excluded
from the landing plan; these component APIs do not certify complete artifacts.

`emit_continuation_dispatch` now emits the planned normal/replay control flow.
An iterative task stack handles source nesting and a 32-way recursive bucket
topology without native recursion. Buckets drain a boundary call's results
through the next normal chunk before closing their empty block. The last
child emits outside all bucket labels so source region results retain their
original types. Replay gates reject invalid call ordinals, skip preceding
normal chunks, enter the selected nested region and force the saved `if` arm.
Gates use a branch table for dense destinations and compare range boundaries
when many call ordinals share a destination.
Typed entry-parameter bridges preserve multi-value block and arm inputs.

Original symbolic branch targets are translated through the inserted labels,
including branch tables, reference branches, typed casts, modern catch targets,
legacy rethrows and delegates. Source local reads/writes use compacted physical
or virtual scratch storage; typed reference calls narrow the stored generic
callee before invocation. Detached source regions remain omitted and retained
tail-call suffixes remain distinct from semantic reachability. A caller can
bind the original function label and source returns to a typed common exit
block, allowing scratch cleanup after normal exits. The dispatcher delegates
frame restore/capture, escaping exceptions, tail transfers and catch reseeding
to the function-wide wrapper.

The emitter declares no helpers. Hooks supply frozen call routing and module
state/exit rewriting, and must balance any additional control frames they emit.
Default limits are 32 MiB output, 64 MiB conservatively accounted emitter
metadata and 104,857,600 work units per function; branch-table buffers are
checked separately before allocation. Node fixtures capture through a private
exception, discard activation locals, restore a test scalar frame and replay
against the source function's result and call trace. They cover wasm32/wasm64,
changed arm conditions, multi-value inputs, loops, branch tables, typed catches,
scratch spill round trips and common exit cleanup. A 4,097-call fixture crosses
all bucket levels with emitted nesting below 128, and a 1,024-region fixture
executes without recursive source emission. Reference call/branch fixtures
and legacy rethrow/delegate fixtures exercise normal execution, not reference
or owned-exception frame replay. These dispatcher fixtures use a private test
frame store. Native linked-frame composition, source exception normalization
and production module-state integration are described below.

`NativeActivationPlan` and `emit_native_activation` now compose the dispatcher
with linked-frame scalar capture/restore, a function-wide private-tag catch,
live allocation-failure restart and a typed common exit. In a frame with
shadow-stack scratch, an outer exception reference boundary releases it before
propagating escaping exceptions. Other frames have no such boundary.
Scalar frame I/O can use the shared codecs or inline loads/stores; scratch
payloads use bulk frame copies before commit and after restore. Planning
extensions reserve wrapper temporaries before the local layout freezes.

`ActivationSupportCatalog` freezes frame-selection, unwind-transport and
resume-thunk recipes. Frame selection preserves the call index and selects
module-owned abort scratch when reservation returns zero. Transport helpers
convert an ordinary unwind return to the private tag and consult the process
resume table during replay. Direct activation calls can remain lexical.
Scalar resume arguments follow the existing zero-argument/peek policy;
reference arguments decode the frame's universal vector prefix before entering
the source signature, including checked narrowing for non-nullable types.
Planning and
per-helper emission are separate; no helper retains source instruction bodies
or a module-wide activation IR. The frozen catalog retains a bounded transport
index so the emission pass can resolve existing helpers without declaring new
ones or retaining all function-local route plans.

`TailTransferPlan` consumes selected original tail points from the control
closure. Local direct tails keep their lexical target; imported, indirect and
reference tails, and a tail call to the continuations' suspend function,
become `return_call` to the matching frozen unwind transport.
The plan can be rebuilt against the read-only frozen catalog during emission.
Transparent tail-only bodies preserve their original locals and need no
activation frame. In a rewritten activation, the capture wrapper releases
virtual-spill scratch before every emitted tail transfer while preserving its
argument stack and tail return. Default planning limits are 64 MiB of
conservatively accounted metadata and 104,857,600 work units per function;
function emission has its separate output limit.

Replay finds no frame for a function whose last call before the capture was
a tail call. It calls that function again from its start, so what the
function did before the tail call happens twice, and it traps if the
function can also save a frame at another call. On-demand resume calls the
leaf directly and has neither problem. The SDK's compiler emits tail calls
only with `-mtail-call`.

`FrozenReferenceKinds` maps final heap types to frozen reference codec classes
once per module. `NativeReferenceIo` plans per-function reference save/restore
guards, sharing adjacent landings that have identical slot/null sets. Saves
finish the transient vector builder and write its durable ordinal before frame
commit. Restores decode only the selected landing's live references and restore
known-null locals directly. These operations use the supplied frozen codec
providers; they do not generate the GC or exception reconstruction providers.

Focused Node fixtures compose these native pieces with the runtime import ABI
and a validating test journal. On both pointer widths, with shared and inline
scalar codecs, they check nested frame reserve/commit order, header selectors,
rewind consumption, live restart on allocation failure at either activation,
and nonlexical resume routing while preserving carried values. A separate
fresh-instance fixture checks externref aliasing, typed function reference
parameters, universal vector positions and direct null restoration at two
capture landings. Both fixtures use readable standalone JavaScript journals
under `tests/fixtures/streaming_*_replay.cjs`.
Tail fixtures execute journal checks on both memory/table widths. They cover a
100,000-step direct tail chain, indirect and reference tails, replay that skips
eliminated callers, and scratch cleanup before normal, private-unwind and
foreign-exception tail exits. The direct chain retains its self `return_call`
and eliminated callers neither save nor consume journal frames.
`NativeActivations` now owns the module-wide declaration schedule without
retaining these local plans. Its first pass loads one selected original body,
reserves transports, resume thunks and catch block types, then releases that
body and plan. A separate pass reloads each activation to intern scalar codecs
after support indices are final. Emission rebuilds one local plan, resolves
only frozen types/codecs/transports, emits it and releases it. Dense activation
ordinals and resume entries are the compact per-function state. Source hooks
also run for transparent tails and functions outside the capture closure.

The catalog borrows the original immutable input bytes; emission checks input
and body identity in constant time instead of hashing the full module for every
function. Default module metadata is 64 MiB, with 524,288,000 original-operator
visits across planning passes. Visits are charged before body decoding;
function-local analysis, work, IR and output limits still apply separately.
Unknown source roles, unplanned shapes, changed bytes and resource failures
reject explicitly. No all-function body or activation-layout cache is retained.

Generated indirect transports now carry the frozen source-table guard policy.
They reconcile after resume-table routing, on normal invocation only; a
private replay never reads the source table. The private resume table remains
outside source tracking.
Constructor provenance and table/drop hooks compose with already-lowered
source operations, preserving original program points and symbolic branches.

`NativePipeline` now owns the full native component assembly in the library.
It accepts the original scan, an original-index reaching plan and explicit
sink boundaries. It reserves loader adapters and reference providers before
freezing imports, then schedules exception recipes, bootstrap, roots, sparse
tables, source barriers, activations, generated loader capture and identity
catalogs with checked type/function cursors. Emission visits each source body
once and writes through the code/data spools. Catalog and function limits
remain explicit; output-writer failures propagate, and the same frozen plan
can be emitted again. Descriptor budgets are checked before writing a header.

`native::analyze` applies `Options` to the original scan.
It seeds every matching fork import, every side-module function import, raw
loader imports and conservative dynamic dispatch. It rejects previous private
runtime imports, exports and metadata. Valid compiler facts use private SQLite
relations with the requested effective-type policy. Missing, stale or unsupported
facts allow the bounded native baseline; storage and solver errors fail the build. Dlopen facts preserve the explicit side-module
contract, including automatic full-entry planning for returning function
pointers. No facts database survives into helper or source emission.

The frozen assembly now includes host `_start` and thread resume boundaries,
side-module constant ABI markers and sink replay selectors. Thread boundaries
and other generated transports guard process tables after their replay
routing: normal dispatch reconciles, but a private replay routed through the
resume table never reads the source table and does not reconcile it. A
checkpoint replays while its thread still holds the archive reader, so a
reconcile there would wait on a writer that a peer parked in the same freeze
keeps busy. The public i32 table index is zero-extended for table64. Sink
descriptors group equal result signatures and preserve dense frame ordinals. Unexpected sink returns go back
to the host's invariant check, while genuine guest traps remain traps.

The shared full-provider replay fixtures now use this policy and assembly.
Their helper adds diagnostic exports without owning the activation schedule
or source rewriting. `NativePipeline` deliberately emits no fork capability
certificate. The higher-level `native::instrument` now finishes the artifact:
it emits the existing capability, linked-frame, module-state and unwind
descriptors for the selected role, declares features through a bounded writer,
then validates functions serially. It releases analysis and pipeline catalogs
before output validation. Its result owns immutable file-backed bytes rather
than a whole output `Vec`.

The CLI, SDK/package builds and library `instrument`, `analyze` and
`sink_report` use the native pipeline exclusively. There is no backend selector
or whole-module fallback. Discovery and sink reports name original functions,
omitting generated helpers. The Vec-returning library convenience API copies
the final artifact; normal CLI builds retain file-backed output. Entry tests
execute normal, fresh and failed-capture replay across both pointer and table
widths, including the table-generation guard.

Native direct calls to materialized activations replay lexically when the
callee has no fork-reaching tail transfer. The callee restores its parameters
on entry and owns its private unwind postamble. Catalog routing remains for
imports, indirect/reference calls and possible tail-transparent targets.
This avoids retaining routing frames for ordinary direct recursion and its
abort replay, without introducing a new tail-call feature requirement.

The CLI snapshots the opened input before analysis and publishes pathname
output only after transformation, optional Binaryen optimization and validation
succeed. Permissions come from that same opened source. Failures leave the
destination's bytes and mode intact, including in-place instrumentation. The
final rename replaces the destination entry: an output symlink is replaced
without changing its target. A nonparticipating module keeps original section
headers and debug bytes verbatim, removing compiler facts only, and does not
run the optimizer.

On Unix, snapshots and intermediate artifacts use private unlinked files;
their last writable handles close before read-only maps escape. Mutable user
and optimizer files are never mapped. Other platforms use anonymous immutable
maps. `--max-input-bytes` and `--max-output-bytes` default to 8 GiB each; section
spools also stop during writes at their configured limit and the Wasm u32
section-length ceiling. These byte caps cover instrumenter-owned storage and
validated optimizer results; they do not bound Binaryen's own process memory.
Optimizer paths remain private, and its result is copied into an immutable
snapshot before validation and atomic publication.

The shipped CLI uses ordinary input and output paths. Private inherited-file
descriptor preparation is deferred with the automatic preparation service.

Focused evidence includes file-limit/failure tests, real post-optimization,
12 main/dynamic/side and memory32/64 artifacts accepted by the production host
contract checker before/after optimization, and capture/parent replay through
the production continuation coordinator. These checks also pass through
Vitest's normal global setup. A separate 16-case native process matrix builds
existing C probes through the current SDK, compiler-facts path and default
Binaryen post-optimizer on memory32 and memory64. Real kernel/process workers
exercise direct/indirect and loop forks, stack carryovers, child/grandchild
replay, signal handlers, pthread entry replay and root/later continuation
allocation failures followed by recovery. The fixtures carry the current ABI
contract stamp and require clean stderr. The ABI snapshot check also passes.
The latest focused source passed 28 Node and 57 browser checks; broader
workspace and conformance reruns are part of the default-backend rollout.
See the dated comparison reports for exact validated revisions.
The [complete-transform memory comparison](measurements/2026-10-24-native-fork-instrumenter-full.md)
now covers seven controlled examples, three fresh runs per backend, identical
inputs, bounded atomic I/O and separate host-contract/normal-execution checks.
It excludes post-optimization and does not establish large Codex capacity.

A shared Node fixture now composes the real native GC and exact-tag exception
providers, activation frame vectors, modern reference catches, globals,
sparse tables and segment lifetimes. The assertions run on both pointer widths with shared and inline scalar
codecs. Normal execution, fresh-child rewind and allocation failure at either
activation preserve GC/exception cycles, typed non-null resume parameters,
function/externref aliases and arrays rebuilt from parent-dropped segments.
A transparent indirect tail commits no extra frame. Wide mutable-global
arguments force virtual scratch; changing their source global before replay
still delivers the captured argument bits. Scratch checks preserve the existing
ABI's restored fork-time stack-pointer floor for replayed prologues.

`declare_function_catalog` now exports a fixed table containing only original
functions, in source ordinal order, followed by the explicit bootstrap entry.
Private runtime, provider, harvest and continuation helpers have no source
function ordinal. `NativeResumeCatalog` emits the existing descriptor and
fixed thunk table from strictly ascending frame ordinals; it supports sparse
entry subsets without changing the ordinals stored in frames.

`StaticRootPlan` discovers immutable GC global roots and aliases, allocating
nonempty table initializers and allocating live element expressions directly
from the original scan. It retains bounded source coordinates and visits no
function IR. `NativeStaticRoots` freezes a null-initialized anyref harvest table
and one helper. That helper reads globals/table slot zero or copies an exact
segment item, so it never reevaluates an allocation or hoists a permanent
reference global. The host must harvest before explicit bootstrap, register
weak coordinates, clear every buffer entry and pin only roots named by the
current replay transaction before applying overlays or segment drops. Declared
segments are already dropped at instantiation and supply no harvestable root.
Discovery and emission enforce metadata, work, index and output limits; data
payloads stay outside retained metadata.

Native output runs catalog/replay assertions on both pointer widths with
both scalar codec policies. Static-root
and resume descriptor bytes match on ordinary inputs. Original function exports
and bootstrap match their catalog slots, helpers stay excluded, and harvest
adds no reference globals. Fresh replay preserves identity across imported and
aliased immutable globals, primitive/array roots, table initializers, passive
and deferred active elements, frame locals and sparse table state. Cleared
harvest buffers retain no roots. Static aggregate identities use fresh child
coordinates rather than structural clone recipes. The composed activation
fixture now resolves function recipes and resume routing through these actual
catalogs instead of export-name lists.

Allocating declared element expressions have no observable identity after
instantiation. Harvest skips those roots rather than attempting `table.init`
on an already dropped segment. Original-source and native replay assertions
cover this case.

These component fixtures supplement the full-transform and process integration
checks described above. Their isolated results do not establish production
memory usage; the dated complete-transform measurements record that evidence.

`wasm-fork-instrument input.wasm --streaming-scan` runs that diagnostic scan
without producing an executable. It reports
function/operator counts, maximum source body size and, when facts are
present, hash-checked definition binding (`--no-facts` skips binding). It
does not run an optimizer.

Production `instrument`, `analyze`, `sink_report` and normal CLI output use the
native pipeline. The former Walrus transform has been removed; Walrus is a
dev-only parser used by some structural tests, never an instrumentation backend.
The [backend-removal verification](measurements/2026-10-25-native-only-instrumenter.md)
records fixed regression expectations and real-package byte comparisons.
See the [dependency map and migration plan](plans/2026-10-22-streaming-fork-instrumentation.md).
The [front-end memory measurements](measurements/2026-10-23-streaming-instrumenter-front-end.md)
compare six controlled examples and explicitly exclude the full transform.
The separate [facts/sink memory measurements](measurements/2026-10-23-streaming-instrumenter-sinks.md)
cover seven controlled examples through native sink planning, including the
large-body allocator regression found and corrected during measurement.

## State machine

Every instrumented module carries a single mutable i32 global, `_wpk_fork_state`,
and one mutable pointer global, `_wpk_fork_buf` (i32 for wasm32 programs, i64
for wasm64). The pointer is zero while the state is `NORMAL` and holds the
address of the active root chunk's module prefix otherwise.

```
                   wpk_fork_unwind_begin(buf)
     ┌─────────────────────────────────────────────────────────┐
     │                                                          ▼
┌────┴──────┐  wpk_fork_unwind_end()   ┌─────────────┐
│  NORMAL   │ ◀──────────────────────  │  UNWINDING  │
│  state=0  │                          │  state=1    │
│  buf=0    │  wpk_fork_rewind_begin   └─────────────┘
│           │  ─────────────────────▶  ┌─────────────┐
│           │  wpk_fork_rewind_end()   │  REWINDING  │
└───────────┘ ◀──────────────────────  │  state=2    │
                                       └─────────────┘
```

- `NORMAL` — ordinary execution. Gated ops and gated calls run normally.
- `UNWINDING` — the stack is being torn down. Each instrumented function runs
  its unwind-only call-site bridge, reserves a complete linked node before the
  first frame write, then runs its postamble to finish the payload, commit the
  node, and return a default value; the runtime-exported
  `wpk_fork_unwind_end` is called once the top of the stack is reached.
- `REWINDING` — the stack is being rebuilt from saved frames. Each
  instrumented function loads its frame and jumps straight to the matching
  call site via switch-dispatch. Body chunks before the chosen post-call
  landing are skipped, so non-fork-path calls and side-effecting operations
  in those chunks do not re-run.

The host drives the state machine externally. User code never writes to
`_wpk_fork_state` directly.

## Exported ABI

The tool injects seven exports into every instrumented module. Names are
exact — they are part of the kernel ABI and tracked by the snapshot check
(see [abi-versioning.md](abi-versioning.md)).

```
wpk_fork_unwind_begin(buf: ptr) -> ()
  Precondition:  state == NORMAL
  Postcondition: state := UNWINDING
                 _wpk_fork_buf := buf
                 *(buf + 0) := buf + frames_start_offset
                 All mutable scalar globals snapshotted into buf.

wpk_fork_unwind_end() -> ()
  Precondition:  state == UNWINDING and all frames have been drained.
  Postcondition: _wpk_fork_buf := 0
                 state := NORMAL

wpk_fork_rewind_begin(buf: ptr) -> ()
  Precondition:  state == NORMAL (in a freshly-instantiated child)
  Postcondition: state := REWINDING
                 _wpk_fork_buf := buf
                 All saved mutable scalar globals restored from buf.

wpk_fork_rewind_end() -> ()
  Precondition:  state == REWINDING and all frames have been reloaded.
  Postcondition: _wpk_fork_buf := 0
                 state := NORMAL

wpk_fork_abort_begin(buf: ptr) -> ()
  Precondition:  state == UNWINDING after a typed frame-allocation failure.
  Postcondition: state := ABORT_UNWINDING
                 _wpk_fork_buf := buf
                 All saved mutable scalar globals restored from buf.

wpk_fork_abort_end() -> ()
  Precondition:  state == ABORT_UNWINDING and all committed inner frames
                 have been reloaded.
  Postcondition: _wpk_fork_buf := 0
                 state := NORMAL

wpk_fork_state() -> i32
  Returns current state. Exported for host-side assertions.
```

ABI 42 and later modules additionally import three exact `env` functions. A module that
imports any one of them must import all three and carry the linked-frame custom
section described below.

```
__wpk_fork_frame_reserve(frame_size: ptr) -> ptr
  Reserves a complete node and returns its payload address before any frame
  bytes are written.

__wpk_fork_frame_commit(payload: ptr) -> ()
  Publishes the pending node after the activation-owned payload is complete.

__wpk_fork_frame_next(expected_frame_size: ptr) -> ptr
  Returns the next committed payload during rewind and rejects size/order
  mismatches before generated code reads it.
```

### Resume and transit tables

Replay dispatches cross-module and indirect resumes with `call_indirect`
through a resume table, and Wasm-GC codecs pass references through a
host-owned transit table. Current output owns the first and reaches the
second through functions, using the required program extension
[`kandelo.fork-tables.v1`](program-extensions.md#fork-continuation-tables-version-1):

```
kandelo.fork-tables.v1.__kandelo_fork_resume_peek_v1(type: i32) -> i32
kandelo.fork-tables.v1.__kandelo_fork_gc_transit_get_v1(slot: i32) -> anyref
kandelo.fork-tables.v1.__kandelo_fork_gc_transit_set_v1(slot: i32, value: anyref)
export __kandelo_fork_resume_table_v1: (table 1 funcref)
```

The instrumenter defines the resume table after every source table and
exports it, so the module imports no table and its own function table stays
at index 0. Imported tables take the lowest indices; with the ABI-56 imports
`env.__wpk_fork_resume_table` and `env.__wpk_fork_ref_gc_transit` the
program's function table was index 2, and Chromium's baseline tier compiles
`call_indirect` on a nonzero table much more slowly. Every C function-pointer
call paid for it, whether or not the program forked.

Resume slots are process-wide. A transport in one module may resume a thunk
another module exported, so the host mirrors each activation's thunks into
every activation's exported table at the same slot. The resume table is not
guest state: it is outside table tracking and module-state capture. Each
fresh Worker reserves slots from the resume catalogs and fills a slot when
replay first selects its function, before the peek returns it. Reading a
funcref out of a table makes the engine create a JavaScript function, and V8
gives each one an entry in a dispatch table that the whole embedding process
shares, so filling every slot of a large program in every Worker exhausted
that table. Programs instrumented before
this interface import the `env` tables and peek instead, and both hosts
still run them; a module never mixes the two forms.

The control exports identify the state-machine ABI, but they do not prove which
import seeded call-graph discovery. The tool therefore also emits the custom
section `kandelo.wpk_fork.capabilities`. Its two-byte payload is
`[version, flags]`; version 1 defines:

- bit 0 (`0x01`): the module was instrumented with `--entry env.fork`, so an
  `env.fork`-importing side module has complete side-entry coverage;
- bit 1 (`0x02`): a default-entry main module imported both Kandelo's
  dynamic-linker functions and the fork entry, and was instrumented for
  side-module entries as its `--side-modules` contract records. Hosts
  coordinate a side module's `env.fork` only in a main program with this bit.
  A fork-instrumented main program without it and without the fork entry
  hosts side modules without fork (see "Fork sinks and compiler facts"); any
  other main program without it refuses a fork-instrumented side module at
  `dlopen`;
- bit 2 (`0x04`, `WPK_FORK_CAP_ACTIVATION_STATE_SAFE`): the instrumenter
  emitted and validated the complete ABI 43 activation, reference, exception,
  module-state, and table-reconstruction contracts required by a fresh module
  instance.

ABI 43 requires exactly one two-byte capability section, version 1, with bit 2
set. Unknown bits, missing/duplicate/malformed sections, or a missing safety bit
fail artifact validation before execution. Role bits retain their existing
meaning and are still required for side-entry and dynamic-linking replay where
applicable. The safety bit is not inferred from the seven control exports:
ABI 42 emitted those exports while still depending on module-instance
reference tables. A copied safety claim also cannot upgrade a normal ABI 42
program because the program ABI marker must match 43.

ABI 16/18 role-marker compatibility remains historical parser-test coverage;
it is not a launch fallback for an ABI 43 kernel. Changing the capability
encoding or meaning requires another ABI bump and regenerated snapshot.

### ABI 43 deployment and rebuild boundary

ABI 43 is an artifact epoch, not a host-only update. All fork-instrumented main
programs and side modules must be rebuilt with the ABI 43 instrumenter, then
the affected package archives, bottles, binary indexes, shell closure, and VFS
images must be regenerated against the new cache keys. Kernel, host, SDK/libc,
and generated ABI constants must ship as one coordinated set.

Do not republish ABI 42 artifacts with edited metadata or a copied capability.
The ABI 43 instrumenter refuses inputs that already contain fork control
exports, linked-frame imports, or fork metadata; builds must start from raw
linker output so the new validation sees the original activation and table
state.
The source package projection may be regenerated while developing this epoch,
but broad bottle/index/VFS publication requires explicit release coordination.
Reference-bearing modern C++ exception output and Dash's fork-reachable
`exnref` cleanup state are reconstruction inputs, not package-specific
exceptions. The ABI 43 source-build path now accepts those shapes through the
typed reference and complete-exception recipes. A development rootfs containing
the configured shell closure can therefore be rebuilt, but it is not a
published release artifact. Existing ABI 42 packages, indexes, shell
closures, and VFS images must still be rebuilt through their normal source
paths and must never be relabeled. Broad publication remains a separately
coordinated release action. See the [ABI 43 activation-state-safe artifact
rebuild plan](plans/2026-07-25-abi-43-activation-state-safe-rebuild-plan.md)
for the exact registry generation count, derived-image order, and ABI 42
package isolation boundary.

`ptr` is `i32` on wasm32 user programs and `i64` on wasm64 user programs. The
tool picks the pointer width from the module's primary memory — a memory64
memory yields `i64`, anything else yields `i32`.

The `wpk_fork_resume_thread` entry keeps its host function-table index
parameter as `i32` on both targets. Its lexical indirect call widens that
unsigned index when the original function table uses 64-bit indices.
Memory pointer width and table index width are independent; all four
combinations produce valid instrumented modules.

`wpk_fork_unwind_begin` self-initializes `*(buf + 0)` with
`buf + frames_start_offset` before touching user state. In the linked format,
that initial address is the 16-byte abort selector inside the fixed prefix.
During linked unwind and rewind, generated code overwrites the word with the
payload address returned by the corresponding host hook. The host allocates
the root chunk and passes `root + chunk_header_size` as `buf`; no caller
computes or preallocates a worst-case frame-data footprint.

Every end export clears `_wpk_fork_buf` before publishing `NORMAL`. This
removes the module's stale alias when the host releases or reuses continuation
storage. Address zero is ordinary linear memory, so the clear is an ownership
invariant and defense, not a substitute for correct generated code: no
ordinary-execution path may dereference the buffer global.

## Host Threading Contract

The continuation belongs to the channel that issued `SYS_FORK`. For a
main-thread fork this is the process worker's channel, and the child enters `_start` before
`wpk_fork_rewind_begin` replays to the saved call site.

Each process worker or pthread worker owns a separate host-side continuation
object. This is load-bearing for pthreads: thread instances share linear
memory, but separately allocated mappings and per-worker replay cursors prevent
their unwinds from sharing frame storage.

For `fork()` from a pthread worker, the host must preserve the pthread entry
context as well as the buffer:

- `CentralizedKernelWorker` creates a host-side, one-shot
  `ThreadChannelAttachment` bound to the kernel's exact clone result.
  `attachThreadChannel(attachment, offset)` records that kernel-assigned
  identity, pthread entry table index, and userdata for the thread channel;
  host code cannot provide or substitute a PID/TID.
- `centralizedThreadWorkerMain` overrides `kernel_fork` for instrumented modules
  and drives `wpk_fork_unwind_begin` / `wpk_fork_state` /
  `wpk_fork_rewind_begin` around the pthread function, using
  a dynamically mapped root chunk. `channelOffset - FORK_BUF_SIZE` now stores
  only the active root address used by the kernel-worker fork handoff.
- The kernel reads that address when the thread asks to fork and tells the
  host (`kernel_fork_launch`), with the start routine and argument it has kept
  since `clone`. The hosts copy both into the child init message rather than
  deriving an address from the child channel layout.
- The kernel keeps the calling thread's slot in the child's address space, so
  the child retains only that thread's copied TLS/fork-save/channel pages.
- A fork child created from a pthread enters the saved pthread function from the
  indirect-function table instead of `_start`, then starts REWIND from the
  thread's copied buffer. `_start` is not in that call chain and cannot reach
  the saved fork site.
- That pthread entry function, argument, and buffer remain the child's
  continuation root until `exec` replaces the process image. If the child
  forks again first, the kernel propagates the same root and buffer to the
  grandchild; launching the grandchild at `_start` or rewinding the main-thread
  buffer would replay a call chain that was never saved.

The child does not inherit every parent pthread reservation. POSIX fork resumes
only the calling thread, so dead parent pthread slots become ordinary copied
memory bytes in the child and can be reused by later child `brk`, `mmap`, or
`pthread_create()` activity. Retaining the caller's one slot avoids having to
move the saved `__tls_base`, thread-local state, and fork-save buffer during
rewind.

This path is covered by `host/test/fork-from-thread.test.ts` (including a second
fork in the child before exec), `host/test/fork-instrument-coverage.test.ts`
P-06 (`pthread_create` worker calls `fork`), and K-03
(`pthread_cleanup_push` handler calls `fork`).

## Fork from a dlopened side module

Dynamic linking participates in the same process-wide activation protocol as
the main module. The supported stack is not limited to one main-to-side call:
the event journal records arbitrary main-to-side-to-side nesting, including
calls through shared-table function pointers and side-originated
`dlopen`/`dlsym`. Each participating module owns a separate linked
continuation; the journal supplies their exact leaf-to-root
activation/function order.

The ABI 43 POSIX `dlopen()` path deliberately separates host-owned
instantiation from guest initialization:

1. Libc reads the side-module bytes through ordinary file operations and calls
   `__wasm_dlopen_prepare`.
2. The process worker copies and validates the request, claims loader
   ownership, creates a private transaction, and returns its token without
   entering guest Wasm.
3. Each `__wasm_dlopen_next` advances host-only compilation/instantiation of
   the complete `DT_NEEDED` closure as needed, recording provisional module
   identities, memory/table bases, symbol visibility, dependency/provider
   edges, and rollback ownership. ABI 43 instrumentation has removed every
   native start section and converted active segments plus the original start
   function into an explicit bootstrap, so instantiation cannot enter that
   guest path. The call publishes at most one canonical `() -> ()` bootstrap,
   relocation, or constructor entry in a transaction-owned table slot and
   returns its index.
4. Libc calls that entry only after the import has returned. The initializer is
   therefore an ordinary Wasm-to-Wasm activation and may call another side
   module or `fork()`. The next host call acknowledges the completed stage and
   either returns another entry or atomically commits the public handle.

This staged path is non-reentrant: no host import calls back into Wasm before
returning. ABI 43 libc uses only the staged `prepare`/`next` path. Before call
graph discovery, the instrumenter also replaces either historical canonical
two-, four-, or five-argument `env.__wasm_dlopen` import in place with a local
adapter. Retaining the original function identity preserves direct calls,
exports, table elements, and `ref.func` aliases. The adapter prepares the load
and then tail-calls a generated driver; after the import has returned, that
driver invokes each initializer through the process function table and commits
the transaction. The original two-argument form had no pathname and retains
its deterministic historical `dlopen:<buffer-address>:<byte-length>` module
identity. ABI 43 host and publication guards require the legacy import count
and native start-section count to be zero, so stale or forged safety metadata
cannot expose either the monolithic callback or instantiation-time guest
reentry. Source modules may contain a start section; the zero-count rule
applies to the completed instrumented artifact after its start has become an
explicit bootstrap. `DynamicLinker.dlopenSync()` remains a lower-level embedder
API, not an import reachable from an accepted ABI 43 process artifact. The
next program ABI removes the import and this lowering; see
[required changes for the next program
ABI](abi-versioning.md#required-changes-for-the-next-program-abi).

The staged host can issue internal VFS and mapping channel requests while an
import is active. Those completions set the ABI 43
`REQUEST_FLAG_DEFER_SIGNAL_DELIVERY` bit because process-worker JavaScript
cannot run libc's signal trampoline. The kernel leaves a caught signal pending,
and libc performs an ordinary `getpid` checkpoint after each staged import
returns and before it calls a guest initializer. Fork and clone use the same
ownership handoff. This preserves signal delivery without calling back into a
suspended Wasm import frame and adds no continuation or activation-frame
bytes.

Moving preparation behind a kernel syscall would not eliminate the
process-worker portion of loading. Core Wasm cannot compile arbitrary module
bytes or manufacture the fresh Store-local function, exception-tag, and GC
identities needed by the process table. Those JavaScript objects also cannot
be structured-cloned from the kernel Worker. The kernel may own pathname
authorization, process policy, and serialization, but the process Worker must
still instantiate and register each side module. A syscall-based loader would
therefore require a loader request/yield/resume protocol around the same
process-local work. It could replace the named loader import with the generic
syscall import, but it would not remove the host transition. Safety comes from
returning to Wasm before any initializer is called, not from which import
performs the process-local work. ABI 43 uses the smaller staged-import
protocol.

The main fork trampoline is captured before side exports enter the symbol
table, so a later extension cannot interpose the coordinator's `fork` target.
Failed loads may leave non-shrinkable null table gaps. Successful archive
events retain exact parent memory/table bases, handle values,
`RTLD_LOCAL`/`RTLD_GLOBAL` visibility, dependency/provider edges, and nested
transaction rollback state. A fresh child recreates modules in dependency
order, pads to and validates their exact bases, registers their function and
exception catalogs, and only then applies the process table journal and
activation replay.

Mutable Dylink `GOT.func` imports are part of that saved module state.
During fresh-child instantiation, the imported-global planner reads their
existing KFMS mutable-global snapshots and initializes each loader-owned
GOT cell with the exact parent table index. It does not search the
not-yet-restored main table and append a duplicate function. Duplicate
imports of one GOT symbol must carry identical saved values, and later
side-export publication must recreate the same index. A saved self-export
index also identifies any table gap created before the parent's export
publication; replay pads to that slot before installing the fresh export,
then the normal sparse table restore replaces the temporary graph. Missing,
wrong-width, or conflicting state fails before continuation replay. This is
a host reconstruction correction within ABI 43: it does not change the KFMS
wire format or require rebuilt guest artifacts.

Only a fork child has that snapshot. A pthread Worker started after a
`dlopen`, or any live Worker reconciling a peer's publication, shares the
process and rebuilds each GOT cell the way the publishing Worker computed
it: by the loader's own resolution, which reproduces the publisher's table
index because replay places the same modules at the same archived table
bases in the same order. The activation says which applies
(`replayImportState`: `"saved"` for a fork child, `"resolved"` otherwise).
Before this distinction a later pthread demanded a fork snapshot for any
side module that took the address of a main-program function (in C++, every
vtable with a pure virtual references `__cxa_pure_virtual`), so its rebuild
failed. A failed replay also releases only its own Worker's index of the
memory it adopted: that region is the process's live mapping (or a fork
child's copy of it), and unmapping it would let the next `mmap` hand the
same addresses out zero-filled under the library still using them.

Pthread workers have distinct Wasm instances, tables, tags, and Stores; no
JavaScript reference is copied between them. Each pthread therefore owns a
local dynamic-linker replica driven by the process archive's generation
journal. A host-private loader-owner lease serializes staged initialization
across workers, while a shorter archive lock publishes complete records.
Unchanged generations take a fast path. This supports `dlopen`/`dlsym` from a
pthread and `fork()` after dynamic loading; the fork child recreates the
calling thread's local replica and process module/table state.

For TLS-bearing side modules, each archive entry also preserves the live
positive `__tls_base`. Replay restores only that mutable global using the
process pointer type. It does not call `__wasm_init_tls`: the child memory copy
already contains live TLS, and reinitialization would overwrite C++ landing-pad
and application `thread_local` state. TLS-relative exports relocate from that
base, while `__tls_size` and `__tls_align` remain scalar constants. A
pthread Worker, or the process Worker materializing a module another thread
loaded, does not replay that base: it gets a block of its own
(`threadLocalStorage: "fresh"`, [architecture](architecture.md)), and its
TLS-relative exports relocate from that block.

Every participating module owns an independent linked continuation. Side and
main nodes may occupy several mappings and may contain a frame larger than one
WebAssembly page. The coordinator completes and validates both continuations
before it sends `SYS_FORK`.

### Borrowed vfork replay

A genuine vfork child cannot run ordinary copied activation or side-module
replay over the parent's live `Shared WebAssembly.Memory`. The ABI 43 vfork
path launches a fresh child Worker that reads the parent's records and frames,
rebuilds the complete activation registry, and gives every active main or side
activation its own child-private fixed prefix. It never changes or unmaps what
its parent saved, nor clears the process launch anchor. If it fails midway, the
suspended parent can still go on from the original stack.

Dynamic-linker reconstruction has a matching fail-closed mode. It accepts
only shared Memory, passive data segments, and a complete loader transaction.
For ordinary wasm-ld modules it suppresses only a start function exported as
`__wasm_init_memory`; an arbitrary start or active data segment is rejected
before instantiation. Complete replay does not invoke relocations or
constructors because the borrowed address space already contains the parent's
live initialized bytes. ABI 43 instrumented side modules already lower their
start and active segments into the explicit staged bootstrap described above.
An in-flight bootstrap, relocation, or constructor is rejected because guest
code at that boundary may write arbitrary shared process memory.

The ordinary mode remains copied fork replay and retains independent
address-space ownership. ABI 43 now distinguishes `kernel_fork(FORK)` from
`kernel_fork(VFORK)`, preserves the mode through unwind and replay, maps it to
`SYS_FORK` or `SYS_VFORK`, and carries it through the kernel and child-launch
protocol. Libc `vfork()` therefore no longer aliases the `fork()` wrapper or
runs `pthread_atfork` handlers.

The vfork mode connects those borrowed APIs to the production Node and browser
launch paths. It retains the parent's Memory, parks the calling thread, and
releases that caller only after successful exec commit or exact child
teardown. The child owns private replay, loader, channel, and continuation
control state even though its ordinary guest loads and stores address the
borrowed bytes. Broad conformance, pristine upstream CRuby selection,
and real resident-memory growth remain release gates
rather than properties inferred from component tests. A sibling-delivered
fatal signal against a compute-running borrower is tested separately. No
Worker API says when such a thread has stopped, so a host ends the parent with
the child instead of resuming it in memory that the child may still write.
JavaScriptCore is the exception: programs carry retirement checks there
(`crates/retirement-checks`), so the child leaves its loop, says so, and the
parent goes on.

## Save buffer format

All values are little-endian and all records are eight-byte aligned. `P` is
pointer width (4 on wasm32, 8 on wasm64). Instrumented modules carry exactly
one 24-byte `kandelo.wpk_fork.linked_frames` custom section. Version 1 contains
the `KLCF` magic, descriptor size, pointer width, alignment, transactional-node
flag, chunk-header size, node-header size, and module-specific fixed-prefix
size. The host validates every field before instantiation.

Continuation storage consists of page-rounded anonymous process mappings. The
root starts with a chunk header, followed by the module's fixed prefix. Later
chunks contain only a chunk header and nodes. Version-1 chunk headers are:

| Offset | Size | Field | Purpose |
|---|---:|---|---|
| `+0` | 4 | magic | `KFCH` |
| `+4` | 2 | version | Linked format version |
| `+6` | 2 | flags | Zero in version 1 |
| `+8` | `P` | root | Root chunk address |
| `+8+P` | `P` | previous | Previous chunk, or zero |
| `+8+2P` | `P` | next | Next chunk, or zero |
| `+8+3P` | `P` | capacity | Mapped byte length |
| `+8+4P` | `P` | used | First unused byte |
| `+8+5P` | `P` | committed tail | Newest committed node; meaningful on root |

The module prefix retains the runtime's active-frame pointer word, a reserved
pointer word, saved scalar globals, and a 16-byte abort selector.
`frames_start_offset = 2P + N` identifies the selector, while the host-visible
fixed-prefix size is `frames_start_offset + 16`. Frame nodes and
tagged-catch activation state are not stored in that prefix.

The prefix is mutable during rewind. Each generated function preamble stores
the payload returned by `__wpk_fork_frame_next` in its active-frame word at
offset zero. A host controller that borrows another instance's frame chain
must therefore copy all `fixed_prefix_size` bytes to separately reserved
scratch, pass the scratch address to `wpk_fork_rewind_begin`, and keep frame
callbacks pointed at the borrowed nodes. Making only the host replay cursor
read-only is insufficient: passing the owner's prefix would overwrite the
owner's active-frame word. Borrowed replay must leave node states and mappings
untouched so the owner can later replay and release them. This is an internal
host invariant used by the connected ABI 43 `vfork()` path.

This does not introduce a new linked-frame encoding. `fixed_prefix_size` has
always been a module-specific value in the version-1 descriptor, and each node
already declares its function-specific payload size. Existing artifacts retain
and report their larger historical prefix; newly instrumented artifacts report
the prefix they actually use. Import/export names, descriptor fields, and host
parsing semantics are unchanged.

After sealing a vfork capture, the process Worker sums the aligned
`fixed_prefix_size` values for exactly the active activations. The fork core
also says how much scratch memory the generated code had taken at one time while
it saved references. `SYS_VFORK` carries those values in arguments 0 and 1. The
kernel accepts at most one control slot: 61,440 prefix bytes and one 65,536-byte
scratch page. It returns `EAGAIN` before it makes the child when either does
not fit. The child takes its scratch memory from there until all references are
made again, and maps its own after that.

At the first fork call, the host maps one page-rounded root large enough for
the chunk header and fixed prefix. Each postamble already knows its own exact
frame size and passes it to `reserve`; no extra frame-size-counting
instrumentation or whole-stack prepass is required. When the active chunk does
not fit the next complete node, the host maps another page-rounded chunk. A
single node larger than a WebAssembly page receives a multi-page chunk.

Allocation is transactional: a reserved node is not linked from the committed
tail until all activation-owned bytes are written. If a later chunk allocation
fails, the reserve import records the positive errno, enters
`ABORT_UNWINDING`, and returns a zero pointer. The still-live activation stores
only its call-site selector in the fixed-prefix scratch and restarts; already
committed inner nodes replay back to the original fork import. The import ends
abort replay, unmaps every owned chunk, restores `NORMAL`, and returns the
negative errno. Invalid metadata, impossible transitions, and cleanup failures
remain fatal integrity errors.

A root allocation failure occurs before `wpk_fork_unwind_begin` and therefore
returns its negative errno without replay. A negative `SYS_FORK` result after a
complete unwind uses the ordinary parent rewind and is likewise returned to
the guest; neither case terminates the parent or creates a child.

The child receives the mappings through the normal process-memory copy and the
kernel's inherited mmap metadata, at the same virtual addresses in version 1.
Parent and child independently walk and unmap their copies after rewind. The
linked format makes chunk boundaries explicit, but version 1 does not rebase
internal pointers or relocate the chain in the child.

Mutable reference globals (`funcref`, `externref`, `exnref`, and typed GC
references) are not stored in the scalar linear-memory header. Generated
module-state helpers save them as
[numbers of references](#how-references-are-saved) during capture and restore
them in the fresh activation before any continuation frame executes. Immutable
imported references are made before the module that imports them. A global outside the fork closure remains
ordinary Wasm state and does not pay activation-frame overhead.

## Frame format

Each instrumented function has a statically known payload size. The size
depends on its scalar user locals and instrumenter-owned frame locals, but the
payload header is uniform. Each payload is preceded by a linked-node header:
`KFCN` magic,
format version, transactional state, previous-node pointer, payload size, and
total aligned node size. That header costs 24 bytes on wasm32 and 32 bytes on
wasm64 before alignment.

| Offset | Size | Field                      | Purpose |
|--------|------|----------------------------|---------|
| `+0`   | 4    | `func_index`               | Ordinal assigned at instrument time |
| `+4`   | 4    | `call_index`               | Which call site within the function |
| `+8`   | 4    | exact catch selector       | Zero outside reconstructed catch flow; otherwise the exact region/arm |
| `+12`  | 4    | reference-vector ordinal   | Process-transaction recipe vector for this landing; zero when none |
| `+16`  | var  | `saved_scalars[]`          | User/synthetic scalars and scalar catch payload union, aligned |

Scalars are grouped by type, widest first (`v128`, `i64`, `f64`, `i32`,
`f32`), which also aligns each one naturally after the 16-byte header. In
scratch-spill mode only the user locals are grouped, because the spill region
must stay contiguous for its single `memory.copy`; the saved scratch base is
grouped with them. The payload is private to
the module that wrote it: only the function's own generated code and its
resume thunk read the scalars, and the host reads only the header. Frames with
the same scalar types therefore share one generated
`__wpk_fork_frame_save_N` / `__wpk_fork_frame_restore_N` helper pair; see
[Generated code size](#generated-code-size).

References are deliberately not copied into the frame and never name a
module-static stash slot. Existing live reference locals and parameters are
encoded into a call-specific process recipe vector; the frame owns only the
ordinal in its existing header word. Definitely-null values need no recipe.
The child decodes each recipe against its own activation, function/static-root
catalog, imported-global owner, GC layout, or exception codec.

This constant-per-frame reference representation is a stack-depth requirement,
not only a space optimization. The standalone PR #701 V8 reproducer measured
an instrumented recursive function falling from 9,959 surviving calls to 6,639
when its declaration grew from four to twelve locals. PR #713 reduced the
generated-local count to eight and recovered 8,536 calls in the same
measurement context; PR #714 replayed pure scalar inputs and restored the
fixture's original four-local declaration. ABI 43 therefore does not add a
generated local or linked-frame field per live reference, recipe, catch arm, or
catch region. Reference-vector entries live in the process transaction arena,
and catch scratch is pooled by simultaneously live type/width rather than
static source count. Absolute engine limits remain platform- and tier-specific,
so these historical measurements are constraints on generated shape, not a
current performance claim.

Synthetic scalar locals include only call arguments and operand-stack
carryovers that cannot be replayed directly. Call sites share them: a call's
saved arguments and carryovers are written just before that call and read
only while it is in flight (to re-push them after it returns, to capture
them when it unwinds, or to replay that one landing), and an activation has
at most one call in flight. So the n-th saved operand of a given scalar type
uses the same local at every call site (`FrameBuilder::saved_call_operand`),
and a function declares as many of them per type as its busiest call site
needs rather than one per site. Reference operands keep a local per site,
because each one is typed by what it refers to and feeds the reference
recipe; region inputs keep their own locals, because they stay live across a
whole region rather than one call. Catch code uses one exact-arm
selector per function and one typed operand-scratch union sized to the maximum
simultaneously selected payload, not one tuple per static arm or region.
Reference-bearing and untagged exceptions are retained through the complete
exception recipe and do not add linked-frame payload bytes. Rewind either
rethrows a saved scalar tag payload or asks the exception codec to materialize
the complete exception before the original `Catch`, `CatchRef`, `CatchAll`, or
`CatchAllRef` control path resumes.

Rewind also avoids inserting a no-argument resume thunk in front of every
materialized direct activation. When the event journal proves that the next
activation is the direct lexical callee, the caller executes the original call
with its reconstructed arguments; the callee preamble validates the expected
activation and function through `frame_next` before consuming it. A universal
thunk would add a second native engine frame for each recursive Wasm
activation and can exhaust the engine stack well before the continuation
chain is exhausted. Indirect/reference calls, cross-module or
tail-transparent boundaries, and targets whose lexical identity is not proven
still use the process resume catalog. Every such boundary is a generated
`__wpk_fork_unwind_transport_*` helper, so the routing lives once in each
helper rather than in each caller: during replay the helper asks
the resume peek for the next event and either calls the resume thunk it names
through the module's resume table or falls through to the original operation.
See [Resume and transit tables](#resume-and-transit-tables). Callers therefore emit
one lexical call for both normal execution and replay. The lexical fast path
adds no ordinary-activation local and no continuation bytes; the
non-consuming event lookup runs only during replay.

Only activations that replay can enter from outside their lexical caller get
a resume thunk and catalog record: functions exported, referenced by an
element segment or `ref.func`, or targeted by a direct `return_call`. Every
other activation is reachable only by direct calls from activations, which
re-execute the call lexically. The catalog's ordinal-to-slot records are
therefore sparse but still strictly ordered; a replay event naming a function
without a thunk fails in the host with "fork replay target ... is not
registered" rather than mis-resuming.

A resume thunk enters its function with zero for every scalar parameter when
that is the shorter encoding. The function's preamble restores each scalar
parameter from the frame before any other code reads it, and its
`frame_next` performs the same identity and size validation `frame_peek`
would. Thunks for functions with reference parameters, or whose float
parameters would make zero constants longer than frame loads, keep the
frame-reading form, because a non-nullable reference signature needs a
decoded value on entry.

## Scratch-frame spill storage

Synthetic scalar spills (per-call arguments, operand-stack carryovers,
SubRegion/IfElse carryovers) are structurally co-live as Wasm locals: the
one unwind handler per function reads every saved local, so no optimizer can
prove two of them disjoint. Call operands are shared between call sites by
construction (see [Frame format](#frame-format)); region carryovers are not.
Baseline-tier
engines (V8 Liftoff) reserve one native stack slot per *declared* local, so
a call-site-heavy function pays that co-liveness in native frame bytes.
CPython's `_PyEval_EvalFrameDefault` (~583 sites) gained ~2,676 spill
locals and a ~21.6 KB Liftoff frame; its ~26-deep import recursion needed
~0.82 MB of worker stack, overflowing browser Web Worker stacks.
`wasm-opt --coalesce-locals` cannot help (measured: ~2,705 co-live locals
remain either way). That measurement predates shared call-operand locals,
which leave fewer functions above the threshold below.

An activation with at least 256 bytes of synthetic scalar spills stores those
spills in scratch space on the guest shadow stack. Functions with separate
ordinary and replay dispatch use a 32-byte threshold. They can also place up
to one-third of their non-parameter scalar locals in scratch, starting with
those accessed least often in the Wasm body and skipping any with more than
eight accesses. This keeps frequently used locals available to the engine's
register allocator. Putting a source local in scratch also enables scratch
mode for the activation.

- Entry: `SP -= scratch_size; base = SP` (one added pointer-width local),
  the same discipline as `crates/wasm-local-root-spill`. `SP = base +
  scratch_size` is emitted before every function exit — returns, tail
  calls, br-to-entry, and uncaught throws including the postamble's
  private unwind throw — and `SP = base` is reseeded at catch landings to
  reclaim scratch leaked by exception propagation.
  When scratch holds source locals, ordinary entry clears the region to
  preserve Wasm's zero initialization for those locals.
- Spill sites store through one reused temporary local per value width
  (`local.set tmp; local.get base; local.get tmp; T.store base+off`);
  reload sites are `local.get base; T.load base+off`.
- The scratch layout mirrors the frame-node payload's spill region
  byte-for-byte (`scratch_off = node_off - spill_region_start`, offsets
  from `assign_local_offsets`). The postamble publishes the region into
  the reserved node with one `memory.copy` before commit. `base` itself is
  a saved scalar, grouped with the user locals ahead of the spill region.
  The rewind/abort preamble restores it instead of reserving, then refills
  the original region from the selected node with one `memory.copy`.
  Node payloads are one pointer larger than the local-based shape; the
  payload stays private to the module (the host reads only the header and
  the node size), so the save-buffer format, exports, imports and host
  contract are unchanged.
- Reference-typed spills remain locals for reference recipes. The per-seq
  body-input-param locals are re-set on every entry.

`__stack_pointer` is a mutable scalar global, so the existing
`wpk_fork_unwind_begin`/`wpk_fork_rewind_begin` global snapshot already
captures and restores it at its fork-time value. Replay must leave it
there: LLVM's own frames do not re-run their prologues during replay, they
get their frame pointer back from the restored locals, and scratch
behaves the same way. Replay therefore neither reserves scratch nor
reseeds the stack pointer (reseeding runs only while the state is below
`REWINDING`); when the function later returns, it releases to
`base + scratch_size`, the stack pointer its caller had. A borrowed vfork
child therefore replays into the parked parent's own scratch regions, as
its ordinary loads and stores already address the parent's stack; the
parent's later replay refills every region from its unchanged node.

During SDK guest-local capture, the private unwind handler leaves the stack
pointer below the suspended source frames. The SDK's frame transport runs
guest code on that stack, and resetting the pointer to a scratch base before
it finishes could overwrite a suspended frame. The continuation dispatcher
restores the caller's stack pointer when it switches back.

An earlier version re-reserved a fresh region below the restored fork-time
stack pointer on every replayed entry, in the parent as well as in the
child. The replayed spills then sat in stack that the resumed code
reuses, and the function returned with the stack pointer lowered by the
stack in use at the fork, so a loop that forked below such a function lost
shadow stack on every iteration. bash optimized with `wasm-opt -O2` before
instrumentation has `execute_command_internal` in scratch mode and crashed
in musl's allocator after several hundred `( : )` subshells.
`tests/scratch_spill_node.rs` checks the stack pointer at the replayed fork
call and after the replayed caller returns.

A module without a locatable mutable `__stack_pointer` global of
the module pointer width falls back to the local-based shape.

Measured on the CPython stdlib import chain (2026-09-22,
`KANDELO_NODE_WORKER_STACK_SIZE_MB` sweep): worker-stack requirement
0.82 MB → 0.31 MB (uninstrumented floor ~0.27 MB); max co-live locals
4258 → 1585; `python.wasm` ~112 KB smaller. Scratch-mode capture/replay
is covered by `crates/fork-instrument/tests/scratch_spill_node.rs`.

## Generated code size

Nearly every function in a large C++ program can reach `fork()` through
indirect calls, so per-function instrumentation overhead multiplies across
most of the module (Quickshell: 51,942 of 65,901 functions). Browsers compile
all of it, and Firefox caps compiled code at 2 GiB per process. The transform
therefore keeps each rewritten function small with these encodings; none
changes the save-buffer layout, frame header, imports, exports, or custom
sections:

- **Shared calls within each dispatch path.** A call whose replay re-executes
  the same operation is emitted once within that path. Direct activation
  callees validate the next frame themselves. Indirect, reference, and
  imported boundaries use transport helpers for process resume routing
  (see [Frame format](#frame-format)).
- **Separate ordinary dispatch for large switch loops.** In functions with
  2,048 to 16,384 source operators and no source exception handlers, the
  instrumenter looks for a loop with no parameters and at most one result
  enclosing the largest retained `br_table` with at least 64 explicit targets
  plus the default. If the loop contains a fork-replay landing, it emits
  two copies of the loop. The replay copy can reach the saved landing and
  finish the resumed iteration. On the next visit to the loop header in
  ordinary mode, execution branches to the copy without replay gates.
  Ordinary entry takes the same branch before executing the first iteration.
  Both copies share the frame layout, call ordinals, unwind handler, and exit
  cleanup. Selection depends on the linked input and applies on every host.
- **One unwind catch per function.** Each function's body sits in a single
  `try_table` that catches the private unwind tag. Only a function with
  shadow-stack scratch gets a second, outer `try_table`, which catches every
  exception to release the scratch and rethrows it. Handlers are not free:
  SpiderMonkey finds the handler for each Wasm frame an exception passes by
  scanning the handler list of the frame's code block in order, and the
  baseline tier compiles the whole module into one block. An extra handler
  therefore lengthens the scan for every frame, including frames without a
  handler (measured in
  [`FIREFOX-WASM-HANDLER-LINEAR-SEARCH`](../tests/runtime-workarounds/FIREFOX-WASM-HANDLER-LINEAR-SEARCH/entry.md)).
  The unwind handler calls
  `__wpk_fork_select_unwind_frame(call_index, frame_size)` and branches to
  the postamble or the abort restart. A function with two or more
  fork-reaching call sites records each call's static index in one i32 local
  (`i32.const <index>; local.set`) immediately before the call; a function
  with one call site passes the constant zero and declares no local. A
  per-call `try_table` with its result and catch blocks was the largest
  per-call cost in the module and also the most expensive construct in
  baseline-compiled code. The one local is not a per-reference, per-recipe,
  or per-catch local: measured on the PR #701 recursion shape with two fork
  call sites, it did not change the surviving recursion depth on V8 (Liftoff
  and optimized) or SpiderMonkey (baseline and optimized).
- **Shared frame codecs.** The postamble passes its ordinal, catch selector,
  and local-resident scalars to `__wpk_fork_frame_save_N`, which writes the
  header and scalars and, when nothing else writes the payload, commits it.
  The replay preamble calls `__wpk_fork_frame_restore_N`, which consumes the
  frame with `frame_next`, publishes it in `*(buf + 0)` and in the
  instance-private `_wpk_fork_frame` cursor, and returns one value (the catch
  selector or the first scalar); the preamble loads the remaining scalars
  through the cursor. A helper returning every scalar as multiple results
  would keep them all live on the caller's value stack, and baseline
  compilers size the native frame for that peak: on the P-10 recursion
  fixture it cut V8 Liftoff's surviving depth by a quarter. Reference-recipe runs likewise call
  `__wpk_fork_refs_save_N` / `__wpk_fork_refs_restore_N`. Helpers are keyed by
  type shape and shared across functions. Frames whose scalar count exceeds
  engine parameter limits keep the inline sequences.
- **Compact replay dispatch.** The frame restore helper and the frame
  selector record the selected call index in the instance-private global
  `_wpk_fork_call_index`. It is added after the saveable-globals scan, so it
  is never snapshotted and is not host-visible. It is read only while
  `state >= REWINDING` (or in the postamble after selection), so its value
  outside replay is never consulted. Dispatch is a `br_if` state guard
  followed by `global.get; br_table`; a region with one landing uses only the
  guard, and a landing with nothing before it needs no dispatch.

Measured on Quickshell (29.4 MB raw link, 2026-10-02), the code section went
from 67.1 MB to 38.0 MB and the file without its name section from 80.7 MB to
51.4 MB. The added code per instrumented function went from a median of 370
bytes to 158 bytes (p90 1,697 to 672). SpiderMonkey compiled 12 copies of the
module before running out of memory with lazy tiering, up from 6 (7 with
eager tier-2, up from 3). For bash, instrumentation overhead in the code
section fell from 1.68 MB to 0.67 MB. These are historical measurements of
the previous implementation; its emitter-attribution diagnostic was removed
with that backend.


## How a program resumes after a fork

An instrumented program saves its call stack when it forks. Two modes
resume it, chosen with `--resume`:

- **On demand**, the default. The program carries only the code that saves
  its stack, and a map. When a stack has to be resumed, Kandelo generates
  the code that continues it ([On-demand resume](#on-demand-resume)).
- **Replay** (`--resume replay`). Every function that can be on a forking
  stack also carries code that re-enters it from a saved frame, behind a
  check at each call. That code runs in normal execution too, so programs
  are larger and most run slower; the measurements are in the
  [design](plans/2026-12-18-on-demand-fork-resume-design.md). It remains
  for a program that needs legacy exception handling on the fork path,
  which on-demand mode refuses, for one that must run `wasm-opt` after
  instrumentation, and for comparing the two.

A program and the libraries it loads must use the same mode if a fork can
have both on the stack. A stack that mixes them fails its resume with an
error that names the modules.

Sections of this document that describe preambles, gates, resume thunks or
rewinding describe replay mode.

## Optimization around instrumentation

A fork-using program goes through Binaryen's `wasm-opt` at most twice:

1. **Before instrumentation, only if the package asks.** The SDK holds
   clang's post-link `wasm-opt` back for a fork-capable module and leaves
   it as `wasm-ld` wrote it, so the compiler facts still describe the
   linked functions (see "Links" in the
   [SDK guide](sdk-guide.md#compiler-facts-for-fork-instrumentation)). A
   package can request the pass with a
   [fork optimization profile](package-management.md#fork-optimization-profiles)
   (`pre`). Prefer that to a `wasm-opt` call in the recipe. The profile
   drops the compiler facts, which would describe the wrong code, and any
   DWARF, which keeps Binaryen from inlining and merging functions. The
   [analysis without facts](#fork-sinks-and-compiler-facts) then plans from
   the rewritten code.
2. **After instrumentation, only in replay mode.** The CLI runs
   `wasm-opt -Os --skip-pass=constraint-analysis` over its own output
   (`--post-optimize`; `$WASM_OPT`, else `wasm-opt` on PATH). This pass
   simplifies the dispatch and frame code the transform adds, merges or
   removes generated helpers, and drops runtime imports nothing calls.
   On-demand output is final as the instrumenter writes it: its resume map
   names exact offsets in the code, so the CLI refuses any
   `--post-optimize` level other than `none`. A program whose package asks
   for no pre-pass therefore ships its code as the linker wrote it.

**Leave the pre-pass off unless a measurement of the program favors it.** This
rule covers programs that can fork. A program that cannot fork has no compiler
facts to lose, and the SDK optimizes it when it links, also when it is
instrumented because it can load modules ("Links" in the
[SDK guide](sdk-guide.md#compiler-facts-for-fork-instrumentation)): grep,
gzip, zstd and jq are 6% to 11% smaller with it and run within about 1% of the
same speed. The exception is a program that uses guest-local
continuations: it is instrumented too, so the SDK leaves it as `wasm-ld` wrote
it.

For a program that can fork, leaving the pass off usually costs a little size
and gains a little speed. For one that depends on its compiler facts, it also
saves a lot of size. Measured on demand on 2026-12-22, from `-O2` first to the
link as the linker wrote it (negative means smaller or faster without the
pass):

| program | instrumented functions | size | zstd size | run time |
|---|---|---|---|---|
| git | 4,411 → 25 | −31.6% | −28.2% | −5.6% |
| gawk | 610 → 767 | +1.0% | −1.7% | −4.6% |
| perl | 2,766 → 3,604 | +4.3% | +0.9% | −4.1% |
| python | 7,903 → 9,743 | +2.9% | −1.0% | −2.6% |
| bash | 1,447 → 1,932 | +3.6% | +0.4% | −2.3% |
| vim | 3,514 → 4,410 | +2.0% | −0.6% | −2.0% |
| SpiderMonkey's `js` | 16,904 → 27,731 | +8.9% | −0.1% | −1.6% |
| find | 1 → 3 | +7.1% | +4.6% | −1.0% |
| php | 21,233 → 23,345 | +1.9% | −0.7% | +0.6% |
| git-remote-http | 2 → 4 | +8.8% | +4.5% | +1.1% |

Run time is the geometric mean over Node.js, Chromium, Firefox and WebKit of
one workload per program that does not measure forking (git-remote-http
without WebKit). Treat differences of about 1% as noise. SpiderMonkey's `js`
was measured again on 2026-12-24. Fork speed was measured for three programs:
without the pass, CPython's first fork is 9% faster, Vim's forks do not
change, and PHP's repeated forks are 5% slower.

**Why the pass makes programs slower is not known.** The times are
measurements, not an effect we can explain, so measure again after a Binaryen
or browser engine update instead of assuming they still hold.

One package output asks for the pass: Git's `git-remote-http`, which needs
almost no instrumentation either way and is 8% smaller with it.

PHP asked for it until its fibers began to use guest-local continuations. The
pass cannot run on such a program: `wasm-opt` would inline the placeholders
that instrumentation replaces, so `--pre-optimize` refuses it.

A large C++ program is the other case worth measuring, because the pass
merges many of its functions: Quickshell's raw link has 108,860 functions on
the full fork closure, and after `wasm-opt -O2` it has 51,960.

`xtask audit-fork-optimization` compares one package output across
optimization profiles. Capture the raw link and the input that the recipe
passes to the instrumenter from the same source build. Use the raw link for
both inputs if the recipe passes it through unchanged. Supply any existing
instrumenter flags after the output directory. Run inside `scripts/dev-shell.sh bash`.

```sh
mkdir -p .scratch
host_target="$(rustc -vV | awk '/^host:/ {print $2}')"
cargo run -q -p xtask --target "$host_target" -- audit-fork-optimization \
    vim vim.wasm vim-linked.wasm vim-pre-O2.wasm .scratch/vim-audit --no-facts
```

The new directory contains the resolver's output declaration, input hashes,
plan reports, final binaries and a `summary.tsv` with plan source, binding
count, instrumented function count, boundary count and final bytes. The
candidates instrument the raw link, a pre-`O2` build and a pre-`Oz` build on
demand, and in replay mode the raw link with final `Os` or `O2` and the
pre-`O2` build with final `Os`. The audit also runs any
declared [program workloads](profiling.md#program-workloads) that cover
the output. Test promising variants with the relevant runtime workload
before selecting a package profile.

The post-instrumentation run skips Binaryen's `constraint-analysis` pass,
which Binaryen schedules at `-O3`, `-O4`, `-Os` and `-Oz` since 133; the CLI
passes `--skip-pass=constraint-analysis` at every `--post-optimize` level.
The SDK's post-link job for modules that do not fork carries the same
flag. A recipe's own `-O2` needs none, because `-O2` does not schedule the
pass. In 133 the pass aborts on FFmpeg's `ff_spatial_dwt` built by LLVM 23
(instrumented or not); 134, which the SDK pins, fixes that. It measured no
worthwhile size or speed win on Kandelo's programs. The skip is to be revisited, not kept by default: see
[`BINARYEN-133-CONSTRAINT-ANALYSIS`](../tests/runtime-workarounds/BINARYEN-133-CONSTRAINT-ANALYSIS/entry.md)
and [Revisit Binaryen's constraint-analysis pass](future-improvements.md#revisit-binaryens-constraint-analysis-pass).
The table below was measured before Kandelo moved to Binaryen 133.

Measured in replay mode on code-section size (static, captured links,
2026-10-02):

| program | wasm-opt → instrument | + wasm-opt after | instrument → wasm-opt |
|---|---|---|---|
| foot | 3,465,173 | −3.3% | −1.8% |
| bash | 1,611,255 | −3.7% | −3.5% |
| git | 5,368,248 | −3.9% | −4.9% |
| python | 8,448,545 | −3.9% | −4.1% |
| php | 16,888,534 | −5.8% | −5.9% |
| waybar | 22,532,525 | −4.4% | −1.1% |
| ruby | 12,769,437 | −3.9% | −4.9% |
| qtgallery | 11,697,323 | −4.4% | +12.5% |
| quickshell | 36,978,834 | −4.2% | +18.7% |

Instrumenting the raw link instead (last column) gives up step 1: every
function of the unoptimized graph gets instrumented, and wasm-opt does not
recover that afterwards. On C programs the difference is small; on Qt
programs it is large.

Why a pass after replay instrumentation is safe:

- The transform is expressed in ordinary Wasm semantics plus calls to the
  `__wpk_fork_*` imports. wasm-opt preserves the module's observable
  behaviour, including those calls, stores to the save buffer, and exports.
- The custom sections the host reads do not depend on positions that
  wasm-opt changes. Imported globals and tables are identified by kind,
  module and name (format 2, ABI 46), and owners are bound through named
  catalog exports.
- A runtime import nothing calls may be removed. Instrumentation is proven
  by the capability section, control exports and descriptors, not by
  imports. Hosts and validators treat every fork-runtime import as optional
  when absent and exact when present, with two rules: the linked-frame core
  (`__wpk_fork_frame_reserve`, `commit`, `next`) is all-or-nothing, and a
  module with frames must import the private unwind tag. A module with no
  fork-path frames of its own imports neither.
- The instrumenter scans its output and declares every Wasm feature it
  uses in `target_features` (`src/target_features.rs`), because wasm-opt
  enables only declared features. The generated code's needs depend on the
  input (atomic guards for shared memories, GC codecs only for GC
  references), so the declaration is derived, not listed.
- The pass drops the name section (no `-g`), and does not run at all when
  instrumentation left the module unchanged. The instrumenter does not carry
  DWARF through, so `-g` could only keep the names: wasm-ld writes them into
  every link, the facts need them to bind, and the runtime does not read
  them. On Quickshell (2026-10-06) the names were 10.3 MB of a 40.6 MB file,
  and `-Os` saved another 0.4 MB over `-O2`. `--keep-names` keeps the names
  for debugging, so traps and profiles show function names.
- A missing or failing `wasm-opt` is an error in replay mode.
  `--post-optimize none` exists to inspect replay's raw output; shipped
  replay artifacts do not use it.

On-demand output drops the name section too, unless `--keep-names` is given.

### On-demand resume

`--resume on-demand`, the default, emits capture code only: no replay preamble, gates,
landing dispatch, frame-restore helpers or resume thunks, and its call
helpers make the call without a replay branch. Nothing re-enters a
function, so the body keeps its own control flow inside one `block` and one
`try_table`, its returns stay returns, and the save follows it. A saved
frame leaves through a helper shared by every function with the same result
types, which unwinds to the caller or, when frame storage ran out at this
frame, resumes it in place (below). Only a function with shadow-stack
scratch needs more, to release the scratch on every way out. The program
imports its
frame storage from the
[`kandelo.fork-resume.v1`](program-extensions.md#fork-resume-version-1)
extension and none of the replay frame imports. The output carries the
capability bit
`WPK_FORK_CAP_ON_DEMAND_RESUME`, a `kandelo.wpk_fork.resume_map` section
that tells `crates/fork-resume` how to generate the code that resumes saved
frames, and a 12-byte `kandelo.wpk_fork.resume_header` with the largest
frame payload, which a forking process reads without copying the map. It
has no replay resume thunks and no `__wpk_fork_resume_catalog`, so the
host takes no replay resume-table slots for it. It exports its globals,
tables, memories and tags by index, except globals that only hold an address
(a `GOT` slot or a constant) and that no activation body uses: a C++ library
has tens of thousands of those. It also exports
`__wpk_fork_resume_functions`, a table
of the functions generated code can call: what the activation bodies call
or reference and what the map names, listed in the map in index order. The
instrumenter narrows the table to that list from the bodies it finally
writes, so each instance holds about half of bash's functions and a third
of CPython's. It also adds three
memory accessors (load i32, load i64 and copy), which the resume map names.
Generated code reaches program memory only through them and the bodies it
copies, never with loads or stores of its own. The resume map
names where each call that can fork ends in the instrumented code, so the mode
runs no post-optimizer and refuses any `--post-optimize` level other than
`none`.

The code that puts a frame's operands back on the stack is the instrumenter's
own, and the generator copies it. The map does not say where it starts,
because the generator can tell: the instrumenter keeps no value on the operand
stack across such a call, so the code starts at the last instruction before
the call that finds none of the enclosing construct's operands there
(`crates/fork-resume/src/landing.rs`). The instrumenter applies the same rule
to its finished output and fails the build where it does not find the place
the instrumenter wrote. Shared-memory translation keeps the rule true, because
it turns each access into a call that takes and returns the same values.
A module whose map is written this way imports
[`kandelo.resume-map.v1`](program-extensions.md#resume-map-version-1).
A library that never reaches fork is still instrumented, because a fork
copies its state; its header and map are present and list no activations.

Shared-memory translation (`wasm32posix-shared-memory`, which derives a
package's grouped variant from the instrumented executable) rewrites every
body, shifts defined function indices past its growth import and appends
functions. It records where each source instruction lands and writes the
resume map again for its output. Translated bodies also call the
translator's access wrappers, so it lists the callable functions again
from the output's bodies, narrows `__wpk_fork_resume_functions` to them,
and exports the globals it adds under the resume export names. It rewrites the accessors' memory accesses like any other
source code, so generated code in a grouped process addresses memory through
the group's translation without either the generator or the host knowing
about groups (`crates/shared-memory-instrument/src/resume.rs`). An
on-demand side module's translation (`--side-module`) carries its map the
same way. On-demand mode does not support legacy exception handling on the
fork path.

[Guest-local continuations](../sdk/kandelo/continuation) resume on demand
too, one function at a time. A resume brings back only the innermost saved
function, and each of its callers when control returns to it, so a switch
costs the same however deep the stack is. The unit is one saved call site,
not one stack: each (activation, call) pair gets one generated function in
the table `__kandelo_continuation_sites`, which the program owns. It takes
the results of the call it stopped at, or an exception that call threw:

1. It restores its frame from the node at the cursor global and calls the
   provider's `restored`, which frees the node.
2. It continues after the call with those results, or throws the exception
   there, so the function's own handlers and destructors run.
3. When the function returns or throws, it calls the provider's `leave`,
   which points the cursor at the caller's node and returns the caller's
   table slot, and tail-calls that slot with the results or the exception.
   With no caller left it returns, or throws, to the dispatcher.

A function that suspends again is saved on top of the callers still saved
from before, which are not touched. A tail call in the original function
becomes an ordinary call, whose result step 3 then hands on. Two kinds of
exception pass through without bringing callers back: the unwind of a
capture, whose callers stay saved, and a JavaScript exception, with which
the host ends a process. The second is recognized by `WebAssembly.JSTag`;
an engine without it does bring the callers back.

A fork in a resumed function saves only the functions that are running. The
callers still saved are in memory, which the child has a copy of. The child
resumes its fork frames as one chain of calls, as above, and the outermost
of them on the continuation's stack ends as in step 3.

Before a resume the provider writes each saved frame's table slot into its
node. It maps the sites it has seen to their slots, and asks the host only
for new ones
([`kandelo.continuation-resume.v3`](program-extensions.md#continuation-resume-version-3)),
so once its sites are known a switch runs no host code, and engines optimize
a site's function across every stack it appears in. The map is in memory,
but its address is in a wasm global: it describes one instance's table. A
forked child, a vfork child and a new pthread are new instances with an
empty table, so each starts its own map, and a vfork child leaves the one in
its parent's memory alone. References are different: a frame saves one as an
index into its instance's own table, and no instance can hand a reference to
another. A vfork child can resume a continuation that holds one, but in
either mode the provider ends the child with `SIGABRT` when a continuation
suspends in it holding a reference, and the parent finds that continuation
finished.

Functions of `dlopen`ed side modules can be on a continuation's stack when it
suspends. A side module that resumes on demand imports the program's
continuation storage beside the host's fork storage
([`kandelo.continuation-library.v1`](program-extensions.md#continuation-library-version-1)),
and one global that every module of the process shares, the capture kind, says
which one a frame goes to. A saved site is therefore a (module instance, call)
pair, and the host generates its function against that instance's exports. The
functions of all modules sit in the program's one table, so the outermost
frame, or any other, may be a module's. A continuation that holds a frame of a
module that was since closed with `dlclose` must not resume, as a thread must
not return into an unmapped library. The host ends the process with an error
if it has yet to generate that frame's function; otherwise the function runs
against memory the module no longer owns.

This needs both modules to resume on demand. If the program or the side module
was built with `--resume replay`, or the program was instrumented before
`kandelo.continuation-resume.v3`, the module's frames can go only to the
host's fork storage, which only a fork opens. The host refuses the first such
frame and ends the process with an error naming the module
(`forkOnlyFrameStorage`). The module's functions may still run between
suspends. An uninstrumented module would leave the suspended stack without a
trace, so `dlopen` refuses one in a program that has continuations. Only a
program built with `--resume replay` before `kandelo.continuation-resume.v3`
does not say that it has them.

Programs built before `kandelo.continuation-resume.v2` carry a resume map
that asks for the earlier code, in which every saved function comes back at
once, each calling the next. The generator still produces it.

When frame storage runs out mid-capture, the fork fails with `ENOMEM` and
the process keeps running, as in replay mode, but without replaying. The
host keeps room for one more frame at the end of the active chunk: the
node header plus the largest payload, which the resume header records
and the generator checks against the map. If the next chunk cannot be mapped, the frame being saved takes
that room and `reserve` returns its payload address with bit 0 set. The
frame saves and commits as usual, then calls
`__kandelo_fork_resume_in_place_v1`. The host seals the capture as an
aborted fork, restores the program's globals, generates continuations for
the committed chain with this frame outermost, and stores the entry in the
one-slot table `__kandelo_fork_resume_in_place`. The frame calls the entry
through that table and returns what it returns. The table call keeps a
JavaScript frame off the resumed stack and works for any result type. The
leaf returns `-ENOMEM`, and the frames above the failing one never unwound,
so they return normally.

[Fork sinks](#fork-sinks-and-compiler-facts) work the same way. The sink
analysis runs in both modes. A sink saves and commits its frame, then calls
the same import, and the host, finding storage intact, forks
(`completeCapturedFork`) instead of failing the capture. In the parent
the entry resumes the sink and the frames below it, the leaf returns the
child's pid, and the sink returns to its uninstrumented callers. The next
fork in the same call of the sink is made by that generated code, which
tail-calls its own replacement: a sink that forks in a loop keeps one
generated frame on the stack, not one for each fork. A child
whose outermost frame is a sink starts at that frame's generated code, and
if the sink returns, the host fails the process, as replay's
`wpk_fork_resume_sink` does, because the frames above it were never
captured. On-demand output lists its sinks in `kandelo.wpk_fork.boundaries`
for that check and exports no `wpk_fork_resume_sink`.

The kernel carries the generator as a Wasm module (host adapter 62). The
process Worker keeps the program bytes for the process's lifetime, and the
generator reads them through an imported function: the sections before
the code and the body sizes to index the program, and then only the bodies
of the functions on each saved stack. The map holds no body offsets,
because the sizes give them. Its memory does not grow with the program's
code, and indexing reads only the windows that hold body sizes. After a
fork the Worker hands it the saved frames, outermost first. It compiles
the module the generator returns, instantiates it against the program with
a cursor at the outermost frame's node, and calls its entry, the outermost
frame's continuation. Each continuation reads its payload from the node at
the cursor and moves the cursor along the node's link to the next frame
inward, so resuming reads the committed chain where capture left it and
never maps memory: a parent resumes after a successful fork even when its
address space is full. Each continuation restores the locals its function
still reads and calls the next frame's continuation directly, so the resumed
stack is a real chain of engine frames. The innermost calls a leaf that
returns the fork result, in the child, in the parent and after a failed
fork alike (`host/src/fork-on-demand-resume.ts`). Memory64 programs resume the
same way: the accessors, node links and cursors are 64-bit, and generated
code addresses memory with the program's pointer type. A pthread that forks
resumes the same way in its own Worker, with its start function as the
outermost frame, and so does the child, whose only thread it is: when the
start function returns, the child exits with status 0. A thread Worker's
generator reads the program's original bytes, because the thread variant
blanks the constructor body and so moves every code offset after it. A
vfork child resumes from the parked parent's frames without consuming
them, and the parent resumes from the same frames after the child's exec
or _exit.

A stack may cross dlopened side modules built with `--resume on-demand`:
the program calls into a library, which forks or calls back into the
program, which forks. Each module instance is an activation with its own
frame storage, so the journal records which instance committed each frame.
The Worker keeps each on-demand instance's module, bytes and exports while
it is loaded (`ForkResumePrograms`). One generated module resumes the whole
stack: it numbers the stack's programs by first appearance, imports each
one's functions and resume entities from `program.<k>`, and walks each
program's chain with its own cursor, `resume.cursor.<k>` (a global of the
program's pointer type), so a frame in a
library calls the next frame in the main program directly, and the
reverse. Stack shapes name programs by content: the main program by its
fork template ID and a side module by the SHA-256 of its bytes, so a shape
means the same in every Worker of the kernel, and modules for stacks that
cross a library are shared like any other. Two instances of the same bytes
on one stack are still two programs of it, each with its own chain and
cursor. `dlclose` drops the Worker's modules for stacks that cross the
library. A stack that crosses both replay and on-demand activations fails
its resume loudly, because neither kind can resume the other's frames.

One generator serves the whole kernel, in its own Worker
(`host/src/fork-resume-service.ts`), so generating never delays another
process's syscalls. A process or thread Worker connects at its first need:
it hands one end of a new `MessageChannel` and a small shared response
buffer to the kernel worker, which starts the generator Worker if none
runs and passes them on. A Worker that needs a module posts its stack and
waits on the buffer, as it waits for a syscall; the generator answers with
the module, or first asks for a program it does not hold, which the
Worker then sends (a main program is the kernel's shared image, so this
copies nothing). A module declares only the types its code and imports use,
with the recursion groups they belong to and refer to: a program has
hundreds, and an engine reads every one a module declares. A forking parent also posts its stack when it seals its
capture, before the fork syscall, without waiting, so the generator works
while the child's Worker starts and keeps the bytes for the parent's own
resume and the child's. If the generator Worker dies, waiting Workers fail
their resume loudly, and the next connection starts a new one.

The generator runs on a private memory whose declared maximum is 64 MiB
plus 4 bytes per resume-map byte of the programs it has indexed (about
65 MiB for bash, 67 MiB for CPython), up to 512 MiB, and holds at most 16
programs; past either limit it drops the least recently used. A map over
112 MiB (`WPK_FORK_RESUME_MAP_MAX_BYTES`) could never fit, so
`wasm-fork-instrument` fails instead of making one. A process
Worker keeps compiled resume modules by stack shape (the 16 most recently
used) and asks the generator only at a resume whose shape it lacks.
Workers report the modules they compile to the kernel worker, which seeds
each later launch of the same program with them, so a later fork child
resuming a known stack never waits. JavaScriptCore charges declared
maxima at construction, so the host's reservation budget counts the
kernel's one generator (`forkResumeGeneratorMaxPages` in
`host/src/runtime-memory-profile.ts`). The 64 MiB base is provisional and
covers generating for function bodies up to about 300 KB; a larger body
makes the generator trap, and the requesting Worker reports the trap with
the generator's memory use. The generator works on one frame at a time and
keeps only the code of the others, so many frames of a large function, as
in a fork deep inside an interpreter, need little more than one.

The capability bit stays outside `WPK_FORK_CAP_KNOWN_MASK`, whose value is
part of the program digest. Package installation and the hosts accept it
only beside the `kandelo.fork-resume.v1` declaration, so replay and
on-demand programs install and run side by side. See the
[design](plans/2026-12-18-on-demand-fork-resume-design.md).

Package installation determines side-module roles from the exact Wasm
custom sections. A `dylink.0` string in executable data, such as LLVM's
object-format support, does not require continuation instrumentation.
Fork imports and partial continuation markers still require the complete
contract.

Do not add `--closed-world` or other whole-program GC type passes after
instrumentation: they may rewrite the GC types the reference codecs
describe in `kandelo.wpk_fork.gc_codec`.

### Optional source-line maps

`--debug-map` reads linked DWARF line information before the transform
removes it. It records the actual emitted ranges of source operations,
then passes a standard source map through the final Binaryen optimization.
A map rather than DWARF carries lines through preparation because Binaryen
moves a source map through every pass, while its `wasm-opt` aborts on DWARF
5 (versions 133 and 134). The host reads only this compact map, bound to the code it
describes.
The flag fails if the input has no usable DWARF; `--keep-names` separately
retains function names. `--debug-map-if-present` uses available line
information but accepts absent or empty line tables; present malformed or
oversized metadata still fails. Rust compiler entry points use this mode.
Preparation inserts the shadow-stack check
([sdk-guide.md](sdk-guide.md#why-an-8-mib-main-thread-stack)) after the
map is built and moves the map with the code it inserts, so a check carries
the location of the `__stack_pointer` assignment it guards. A module that
will be instrumented first loses any checks the SDK link step inserted
(`stack_check::unguard`), before pre-optimization and instrumentation. Both
the link-time check and its removal move DWARF code addresses with the
code, so the map built from that DWARF names the right lines. The
checkpoint coverage rewrite runs before instrumentation and moves code too:
it reports where each run of source instructions went, and the line table
moves with them (`LineTable::moved`).
Compile the linked input with debug information:

```sh
scripts/run-wasm-fork-instrument.sh linked-with-debug.wasm \
  --debug-map --keep-names -o prepared.wasm
scripts/run-wasm-fork-instrument.sh prepared.wasm --debug-location 0x1234
```

The lookup takes an **absolute module byte offset**, as reported by a Wasm
frame with a program counter. It prints JSON containing the exact input
module's SHA-256, the offset, and a one-based source line/column, or a null
location when unresolved. `frames` lists the inlined call stack there,
outermost first, each with its function and position; code that was not
inlined has one frame. A frame without an instruction offset cannot be
resolved by this command. It never opens or fetches a source file.

The optional `kandelo.debug.lines` custom section is appended after Code.
`crates/wasm-debug-info` reads it for the instrumenter, for stack capture and for
the Rust debugger; only the instrumenter writes it.
Its format is the eight bytes `KDBG\x01\0\0\0`, the Code payload's absolute
offset as a little-endian u64, the 32-byte SHA-256 of that payload, then a
flat source-map v3 JSON document. A map that carries inlined call stacks
starts `KDBG\x02\0\0\0` instead; a map without inlined code keeps version 1,
so older readers still read it. Generated columns are absolute Wasm byte
offsets on generated line zero. The binding rejects a map if another pass
changes the code or moves it. The full module hash in lookup output binds
the observation to the actual final artifact; the map's `file` field is
never treated as identity. Regenerate maps through the preparation pipeline
after further transformations. Ordinary preparation removes an old embedded
map rather than copying stale locations.

Source operations lowered to semantic helper calls retain their call-site
locations. Generated helper bodies, activation setup/replay and surrounding
table/segment bookkeeping remain unmapped. Overlapping conflicting DWARF
locations remain unresolved. Optimization can remove functions. When a map is requested, the final
Binaryen pass disables function inlining: otherwise it can replace a mapped
source call with an unmapped generated helper body. Other optimizations still
run, and earlier compiler inlining is unchanged.

**Inlined functions.** The map also records which functions the compiler
inlined. From DWARF's inlined-subroutine entries, preparation gives each
inlined position its call stack: every function from the one the code
belongs to down to the innermost inlined one, each with where it called the
next. The map carries these stacks in the ECMA-426 scopes proposal's
`scopes` and `ranges` fields, in the 2026-11-10 shape that Binaryen 134
reads, keeps through every pass and writes back: each frame is a generated
range whose definition is a zero-width scope naming the function, an
inlined frame's range records its call site, and the mapping keeps the
innermost position and function name. Binaryen 133 drops these fields, so
the SDK pins 134. Preparation re-encodes every map itself, including after
Binaryen, so the embedded map has one writer; a later change in the
proposal's shape becomes a new section version. Kandelo reads only these
call stacks, not the proposal's scope extents, variables or bindings, so
the map does not give locals or variable values.
DWARF and map bytes, line rows, filenames and paths have explicit budgets;
exceeding one fails preparation. Filenames are diagnostic metadata, never
permission to read host files. The source-map reader covers linked DWARF 4
and 5 line tables, including separate compilation units.

`tests/debug_lines.rs` checks actual Node frame offsets from compiled C and
Rust before/after native instrumentation and optimization, plus failure
before destination replacement. The shared worker consumes these maps for
[Rust backtraces](rust-target.md#source-diagnostics-and-backtraces), using the
[versioned stack capture interface](program-extensions.md), and the Rust
debugger (`scripts/debug-rust.ts`) uses them to set source-line breakpoints
and step by line. They cannot show inlined frames or local variables.

## Dispatch schemes

Every fork-path function uses **one of two dispatch shapes**, chosen by the
tool per-function based on call-site topology:

| Scheme                       | When picked                                                                                                                                                                                                                                                                                                                       | How replay reaches the resumed call                                                                                                                                                                                            |
|------------------------------|-----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| switch-dispatch (top-level)  | Every fork-path call lives at the function's top level. Top-level operand-stack carryovers (values pushed before the call's args and consumed after — common in LLVM `*(sp+K) = call(...)` patterns) are absorbed via per-call spill locals (sub-commit 2.4c). Pure scalar call-argument tails can be replayed instead of spilled. | A top-level `br_table` over the `_wpk_fork_call_index` replay cursor, gated by `state >= REWINDING`, jumps directly to the matching `$POST_K` label for ordinary or abort replay (a single landing uses a `br_if`, or nothing when no code precedes it). The chunks between calls run only on the NORMAL fall-through path; carryover spill locals are reloaded in the post-call, followed by spilled or replayed call args. |
| switch-dispatch (nested)     | Some fork-path calls live inside `Block` / `IfElse` / `Loop` / `TryTable` bodies. Sub-commits 2.5/2.6 made this scheme cover: direct-call carryovers at any nesting depth (2.5c), nested-Loop-with-carryover (2.5c side benefit), multi-value-params SubRegion bodies via body-input-param prespill (2.6c). Pure scalar direct-call args and condition-only `IfElse` carryovers can be replayed instead of spilled. | Cascading `POST_K` blocks plus a per-region `br_table` route ordinary or abort replay through each enclosing instruction's own dispatch — see [Nested per-block switch-dispatch](#nested-per-block-switch-dispatch). For multi-value-params bodies, the body's input params are pre-spilled at body entry and reloaded inside POST_0 to bridge the `Simple(None)` POST_K typing. |

Both shapes share:

- The state machine, exported ABI, and save-buffer header.
- The per-function frame layout (header + scalar locals).
- Activation-owned tagged-catch arm and scalar payload state.
- Catch-handler reconstruction by throwing the saved static tag.

Switch-dispatch avoids the need for per-call gating: no chunk before the
chosen `POST_K` runs on REWIND, so non-fork-path calls and side-effect ops
in those chunks never re-execute by construction. The previous Phase 4g
side-effect gating and Phase 4c non-fork-path call gating are no longer
needed.

`streaming::FrameBuilder` plans original calls, operand carryovers and
region ranges. The emitter in `streaming/continuation/dispatch.rs` uses that
function-local plan to route replay through each enclosing region.

Indirect calls (`call_indirect`) are treated as fork-path landings when they
may dispatch to a fork-path-reachable callee in the same table with the same
signature. Discovery is table-aware: active element segments populate their
own table, passive segments count only for tables that can receive them via
`table.init`, and declared segments do not count as table initializers.

Indirect and reference discovery runs to a fixed point without a dispatch-hop
cap. Function-body decoding remains local; compact module summaries retain
the edges needed for closure.

## Per-function replay

A function-local plan records each fork-reaching call's original byte offset,
live scalar/reference state, operand carryovers and enclosing region range.
Normal execution performs the original call. Unwind captures one activation
and propagates the private unwind tag; rewind restores the captured state and
routes directly to that call's continuation. The selected return value enters
the original post-call code without repeating earlier side effects.

Top-level and nested regions share this mechanism. Pure scalar argument
suffixes can be materialized again; mutable inputs, carried operands and
reference identities use captured values. Scalar codec sharing changes helper
placement, while each activation keeps its own payload and exact catch selector.

Current executable examples live in `tests/streaming_dispatch.rs`,
`tests/streaming_frames.rs`, `tests/streaming_catches.rs` and their standalone
Node replay fixtures. The original design plan remains a historical record;
its former whole-module emitters and guard-dispatch examples are not current
implementation APIs.

## Nested per-block switch-dispatch

Functions with nested fork calls use the same region-based dispatch as entry
calls. The plan retains each region's source operands and landing ranges, so
replay enters the captured region without repeating preceding side effects.

### 1. Cascading POST blocks per region

The function-local frame planner and continuation emitter
split each fork-bearing region into chunks separated by **landings**. A
landing is one of:

- **DirectCall** — a direct fork-path `Call` or any `CallIndirect` at this
  seq's level. Same shape as classic switch-dispatch.
- **SubRegion** — a `Block` / `Loop` / `TryTable` whose body is
  fork-bearing. The enclosing instruction is preserved verbatim and the
  per-region `br_table` lands the function-level `call_idx` *just before*
  it; the sub-region's own internal dispatch (built bottom-up by recursive
  invocation of the same transform) routes the rest of the way.
- **SubRegionIfElse** — an `IfElse` whose `then` and/or `else` branches are
  fork-bearing. Both branch ranges are recorded so the cond rewrite (below)
  can pick the active branch on REWIND.

The function-level `br_table` maps each `call_idx` to either a direct
`POST_K` (top-level call) or a `POST_J_ENTER` label positioned right before
a sub-region landing. Sub-regions then dispatch internally via their own
`br_table` over the call_idxs that fall in their range.

### 2. IfElse cond rewrite via `select`

The standard top-level `POST_K` block has type `Simple(None)` (0 → 0).
That's incompatible with an `IfElse` landing because the chunk preceding
the IfElse has to leave the original cond on the stack. The default fix:

- At the end of the chunk inside `POST_K`, spill the original cond into a
  freshly-allocated i32 local, `cond_swap_local`.
- After `POST_K` closes, synthesize a replacement cond using a wasm
  `select`:

```wat
;; chunk leaves orig_cond on the stack, then:
local.set $cond_swap         ;; spill — handled by emit_chunk_tail_for_landing.
end                          ;; close POST_K (Simple(None) is satisfied).

;; post-landing sequence — re-create cond for the IfElse:
push force_flag              ;; 1 if active call_idx in THEN's range, else 0.
local.get $cond_swap         ;; re-push orig_cond.
push (state >= REWINDING)    ;; ordinary or abort replay
select                       ;; (is_rewind ? force_flag : orig_cond)
if (then ...) (else ...)     ;; original IfElse, untouched.
```

`force_flag` discrimination:

- only THEN has fork-path calls → `i32.const 1`
- only ELSE → `i32.const 0`
- both branches → range-membership test on THEN's call_idx range
  (`call_idx - then_lo <= then_hi - then_lo`, unsigned), reading the
  `_wpk_fork_call_index` replay cursor. The normal path selects the value
  away; reading the global touches no memory, whereas the earlier
  `*(_wpk_fork_buf + 0) + 4` load dereferenced address zero during ordinary
  execution.

On NORMAL the rewritten cond evaluates to `orig_cond`, preserving the
program's semantics. On REWIND it forces entry into whichever branch
contains the active call_idx, regardless of `orig_cond`. This avoids
re-evaluating the original cond expression during REWIND — important when
that expression has side effects or reads state that may diverge between
parent NORMAL and child/parent REWIND.

When the original condition is produced by a pure scalar suffix such as
`local.get $depth; i32.eqz`, the suffix is removed from the NORMAL chunk and
replayed in the post-landing sequence instead of allocating `cond_swap_local`
or a frame-backed carryover local. If the condition is not pure, or if an
`IfElse` landing also needs extra carryover values below the condition, the
spill-local path above remains the fallback.

### 3. Carryover-spilling at SubRegion + DirectCall landings

LLVM at -O2 inlines `posix_spawn` into `main` (and similar patterns
elsewhere) and emits a single i32 pushed *before* a fork-bearing block
that's consumed *after* it. The
`os-test/basic/spawn/posix_spawnattr_setpgroup` -O2 fixture is the
canonical instance:

```wat
local.get 0           ;; push __errno_location() — the carryover.
block (result i32)    ;; the block contains kernel_fork.
  ... kernel_fork wrap ...
end
local.tee 1
i32.store             ;; consumes both: *errno_location = posix_spawn_rc.
```

`POST_K` is `Simple(None)` (0 → 0), so the chunk before the SubRegion can't
leave anything on the stack. The fix is to spill the carryover into a
fresh **frame-resident** local at the chunk tail, then reload it BEFORE
the enclosing instruction runs (sub-commit 2.6a — push-before order
replaces the earlier push-after + tmp-result-juggle):

- `CarryoverPlan` holds `spill_locals: Vec<(LocalId, ValType)>`, ordered
  deepest-stack-first. All locals are appended to the function's frame so
  they get serialized on UNWIND and restored on REWIND, matching every
  other scalar user local.
- `emit_chunk_tail_for_landing` pops each value off the operand stack via
  `local.set`, top-of-stack-first, into the spill locals. Net stack effect
  of the chunk inside `POST_K`: 0 → 0, satisfying `POST_K`'s type.
- The post-landing sequence pushes spill_locals[0..] back onto the stack
  in order BEFORE emitting the enclosing instruction. The SubRegion's
  type-params (at the top of the post-push stack) are consumed by the
  instruction; any extra carryover beneath stays intact and ends up below
  the SubRegion's result on exit — matching the original semantics WITHOUT
  needing a tmp_result_local juggle.

The same machinery applies to **DirectCall landings inside nested seqs**
(sub-commit 2.5b/c). At each fork-path call site inside a non-entry seq,
per-call carryover spill locals (allocated from
`compute_nested_carryover_types`, keyed by call_idx) round-trip the
carryover values across UNWIND/REWIND.

The SubRegion spill list is computed by `analyze_subregion_spill_types`
(sub-commit 2.6a; replaces the older `analyze_carryover_depths`), which
tracks the typed operand stack as `Vec<Option<ValType>>` and reports the
full list of values to spill per landing — covering both the SubRegion's
declared type-params AND any extra carryover above them on the parent
stack. The current analyser covers scalar, vector, reference/GC, direct,
indirect, and `call_ref` producers as well as multi-value structured-control
parameters and results. Scalar/vector spill locals join the linked payload;
reference spills join the landing's process recipe vector.

**Multi-value-params bodies (sub-commit 2.6c).** When a SubRegion is a
multi-value `Block`/`Loop`/`TryTable` whose body uses its declared input
params, the cascading POST_K blocks can't expose those params to inner
chunks (POST_K is `Simple(None)`, so the wasm validator forbids reading
from outside its scope). The fix: at body entry, pre-spill the params to
fresh function-local locals; in POST_0's body (just before chunks[0]
runs), reload them via prepended `local.get`s. On NORMAL flow the body
params are saved and reloaded; on REWIND the dispatch br_tables past
chunks[0], so the LocalGets are skipped — exactly the cases where the
params would otherwise be needed.

### 4. Pure scalar materialization

Before allocating call-argument or sub-region carryover locals, the transform
checks whether the values at the landing are produced by a suffix that can be
replayed from an empty stack. The whitelist is deliberately small:

- scalar constants and scalar `local.get`;
- non-trapping i32/i64 unary ops such as `eqz`, `clz`, `ctz`, `popcnt`, and
  integer extends;
- non-trapping i32/i64 binary arithmetic, bit operations, shifts, rotates, and
  integer comparisons.

The materialization whitelist excludes calls, memory/table operations, globals,
reference operations, integer div/rem, floating-point operators,
`local.set`/`local.tee`, and any instruction that needs stack input from before
the suffix. A suffix outside that replay-safe optimization is still supported:
the typed spill/recipe path preserves it instead. This keeps REWIND behavior
tied to the same post-call/post-landing sequence while avoiding frame locals
for common compiler shapes like recursive `walk(depth - 1)` arguments and
`eqz(depth)` branch conditions.

**Function-level analyser invariant.** `walk_seq_for_carryovers`,
`compute_carryover_types`, and `compute_nested_carryover_types` must determine
the exact pushed types for every valid producer that reaches a fork landing.
An unknown slot consumed earlier is irrelevant; an unknown live carryover is an
instrumenter typing defect to fix, not an accepted source-program limitation.
There is no guard-dispatch fallback after the mega-PR cleanup.

## Reference and table-state ownership

ABI 43 retires `_wpk_fork_funcref_stash`,
`_wpk_fork_externref_stash`, and `_wpk_fork_exnref_stash`. The tool never
emits them. Static slots were unsafe twice over: recursive/reentrant
activations could alias, and every fork child starts from a fresh module
instance whose tables are empty. JavaScript cannot generically transfer
`funcref`/`externref` across workers or Stores, and the Table API cannot copy
`exnref`.

Closure and liveness analysis runs before rewriting so functions wholly outside
the fork closure remain untouched. Within a live activation, the generated
representation is selected by value class:

- scalar locals, parameters, arguments, and carryovers use the linked frame;
- `funcref` values use an activation-scoped immutable function catalog.
  Each registry keeps each activation's catalog table, indexed by the
  instrumenter's fixed function ordinals, from activation registration.
  Fork capture, replay, peer-table checkpoints and short table patches
  share those tables. Replay reads one entry when it decodes it. The
  inverse index, which reads every entry, is built on the first non-null
  encode after a membership change, so only a Worker that captures or
  journals pays for it: reading an entry makes the engine create a
  JavaScript function, and V8 gives each one an entry in a dispatch table
  that the whole embedding process shares. Registration and removal
  require an idle registry. Unregister and clear release the tables.
  [Fork catalog measurement](measurements/2026-11-26-fork-function-catalog.md)
- static references use the fresh instance's static-root catalog;
- concrete and abstract GC references use versioned typed struct/array/i31
  recipes with graph identity established before recursive fields, preserving
  cycles and aliases;
- externalized GC values pass through Wasm's `any.convert_extern` /
  `extern.convert_any` bridge so their typed identity is not mistaken for an
  opaque host object;
- an opaque `externref`, which is a value of the host, has no recipe. No import
  gives a program one. If a program holds one anyway, its `fork` ends it with
  "fork: the program holds a value of its host, which a child cannot have";
- complete Wasm exceptions use an exception recipe whose payload references the
  same process graph. A caught JavaScript error has none, and ends a fork in the
  same way. A program cannot reach that by exhausting the stack: no supported
  engine lets Wasm catch a stack overflow.

Reference-bearing function signatures, `call_ref`/`return_call_ref`, nullable
and non-null concrete types, reference arguments/results, and reference
operand-stack carryovers all use those same recipes. A fresh child materializes
providers first, restores module state second, then consumes continuation
frames. Capture, successful replay, abort replay, process-image replacement,
and worker teardown clear transaction-local tables so
instrumentation does not retain stale GC roots.

### How references are saved

A child cannot have its parent's references, which belong to the engine of one
thread. So the parent saves how each is made again, and everything that refers
to it (a frame, a global, a table entry, an object) saves a number. 0 is null.
The list is Rust: `crates/process-runtime/src/references.rs`. A host adds what
only an engine knows: whether two references are the same one.

- **Where it is.** In the program's memory from the first reference on. A child
  reads it at the same addresses, so nothing is encoded or copied for it. The
  record of kind `reference_recipe` says where it is. Each fork has 16 KiB for it
  among its records, which is enough for most programs. Beyond that it takes
  mappings of 64 KiB.
- **What it holds.** For a function, its place in a module's catalog. For an
  object or an exception, its module, type, values and the numbers it refers to.
  Frames name a list of numbers. A deep recursion saves the same list for every
  frame, so the last ones are kept in mind and used again.
- **How a child makes them.** The core gives the host one step at a time: publish
  a static root, allocate an object, make an exception, fill an object. Each
  comes after what it needs. The parent notes that need when it saves an object,
  because it has the module's layouts. Objects that need each other to be made
  are refused.
- **References that a module imports** as immutable globals are made before that
  module exists, by the same steps, for only what they refer to.
- **A full memory.** Once the first 16 KiB run low, one page is kept in reserve.
  If none can be mapped, the next frame is the last one, and `fork` returns
  `ENOMEM` in a program that goes on.
- **Nothing in it is trusted.** The program can write to it. An unknown number,
  source, module or size ends the child. It can only get a function that one of
  its own modules declares.

Constructor provenance is recreated as part of typed GC materialization.
Immutable arrays and mutable aggregates with non-defaultable reference seeds
cannot always be allocated from their final field snapshot alone, so the
recipe records the exact constructor layout, up to sixteen scalar operand
bytes, and typed seed edges. The generated allocate helper registers that same
weak provenance for the fresh child object before releasing its staging
record. Consequently a child can fork again and reconstruct an equivalent
grandchild; it never needs a weak-map entry keyed by the parent's Store-local
object. Nullable constructor seeds, including the unobservable seed of a
zero-length array, remain canonical recipe zero.

Mutable reference globals and tables are module-state, not activation-frame
fields. Generated KFMS helpers save mutable globals, table length, sparse dirty
pages, element/data segment lifetime, and typed entries. Static initialization
is recreated by instantiation; runtime `table.set`, `table.fill`, `table.copy`,
`table.init`, and `table.grow` effects are restored from the process-owned
state. The list of changed pages is Rust (`crates/process-runtime`). It has room
for 288 tables that are changed or shared, and 296 runs of changed pages; beyond
that it joins the two nearest runs of a table, which saves some unchanged pages
too. A generation-published table journal brings pthread replicas to the
same state before indirect/table-reference use. The dynamic-link archive first
recreates side modules at their exact memory/table bases and registers their
function catalogs; table-state replay then resolves entries against those
fresh functions. Publication writes records before the generation fence, so a
reader can never treat a partially initialized recipe as current.

## Catch-handler resume

Catch-handler resume saves a reconstruction recipe, never a parent-instance
exception reference. Normal handler entry records one function-wide exact
region/arm selector. A statically tagged scalar arm stores its tag payload in a
typed scratch union that overlays the maximum active tuple in the linked frame.
Rewind dispatches inside the same `try_table` body, restores the selected tuple,
and executes the selected arm's `throw $tag`. Normal Wasm exception dispatch
reaches the original clause; `CatchRef` receives a new exnref owned by the child
instance.

Reference-bearing tag payloads, vector payloads, `CatchAll`, `CatchAllRef`, and
legacy-EH cleanup handlers use the complete-exception codec. The codec retains
the caught value only for the activation lifetime needed to encode its recipe,
then reconstructs and throws it inside Wasm during replay. It never asks
JavaScript to return an `exnref`.

```
┌────────────────────────────────────────────────────────────────────┐
│ Parent execution (before fork)                                     │
│                                                                    │
│   try_table (catch_ref $tag $handler):                             │
│     callee_that_throws()                   ← throws tag X          │
│   → $handler                                                       │
│     handler_code                                                   │
│       fork()                               ← unwind begins here    │
│       more_handler_code                                            │
└────────────────────────────────────────────────────────────────────┘
                        │
                        │  unwind: save region K, arm A,
                        │          and scalar tag payload in this frame,
                        │          drain frames to top.
                        ▼
┌────────────────────────────────────────────────────────────────────┐
│ Child instance created, memory copied, rewind begins               │
│                                                                    │
│   main() preamble:                                                 │
│     state == REWINDING, load our frame                             │
│                                                                    │
│   try_table body rewind-throw stub:                                │
│     state == REWINDING && catch_selector == (K, A) →               │
│       validate arm A; push saved scalar payload; throw $tag_A      │
│     ← caught by the original Catch/CatchRef clause; CatchRef       │
│       creates a fresh child-instance exnref.                       │
│                                                                    │
│   handler-level preamble (state still REWINDING):                  │
│     resume at the fork() call site with return value = child pid 0 │
│                                                                    │
│   state := NORMAL, execution continues                             │
└────────────────────────────────────────────────────────────────────┘
```

Mixed `Catch`/`CatchRef` lists, multiple arms, distinct target labels,
`CatchAll`/`CatchAllRef`, reference-bearing payloads, recursion, loop re-entry,
and catches followed by an ordinary merged fork all use the same exact
activation selector and process recipe graph. An unknown selector, malformed
recipe, stale process generation, or catalog mismatch traps before child code
can consume partial state; replay cannot fall back to old instance state. See
[Fork from a tagged catch](#fork-from-a-tagged-catch) under "Maintainer notes"
for the implementation.

## Call-graph discovery

Instrumentation only rewrites functions that can transitively reach a seed
import. There are two seeds. `--entry` names the fork boundary and defaults to
`kernel.kernel_fork`. `--checkpoint-entry` names a second boundary and adds to
the first rather than replacing it: discovery walks a seed's callers only, so
naming the checkpoint import through `--entry` would drop `kernel_fork` from
the closure. A program that never forks has no other seed.
`scripts/run-wasm-fork-instrument.sh` and an SDK link that instruments
([Where instrumentation runs](sdk-guide.md#where-instrumentation-runs)) pass
`--checkpoint-entry kandelo.checkpoint.v1.__kandelo_checkpoint_unwind_v1`
when they write an output; the tool's own default is no checkpoint seed.
The fork capability claim describes the `--entry` seed only.

The SDK link finishes a program whose only seed is the checkpoint entry, and
build scripts run the tool on every program they link. The tool therefore
returns such a finished program unchanged (`pipeline::is_prepared`), with
whatever options the run names. A finished program that imports the
`--entry` seed or maps modules is still refused: its recipe may have asked
for settings only its raw link output can honor. The
discovery algorithm in `crates/fork-instrument/src/streaming/graph.rs`:

1. Seed set `S` = { each named seed import present in the module }.
2. **Direct reverse closure.** For every newly discovered callee `g`, add
   every local function that directly calls `g`.
3. **Indirect reverse closure.** If `g` can be dispatched from a function
   table, add every local function that performs `call_indirect` or
   `return_call_indirect` against the same table with a structurally matching
   function type.
4. Repeat steps 2–3 until the worklist is empty.

The output is a function-set `S` that gets instrumented. All other functions
still receive index remapping and any required table, segment or module-state
tracking. They do not acquire an activation frame.

The host-parsed marker exports `__abi_version`,
`__wasm_posix_thread_slots`, and `__get_channel_base_addr` also remain
unmodified even if call-graph discovery includes them in `S`. The host reads
their wasm-ld wrapper bodies directly and does not use them as fork
continuation roots.

The indirect-call step is a may-analysis, but it is slot-sensitive when the
Wasm proves enough facts. Active element segments with constant offsets
populate known table slots. A `call_indirect` whose table index is a literal
`i32.const` or a folded constant `i32.add`/`i32.sub` expression can dispatch
only to that slot, so a same-signature fork-path target in a different slot
does not pull in the caller. Dynamic indexes remain conservative: if the table
contains a matching fork-path target anywhere, the caller stays in `S`.

Unknown table state also remains conservative. Passive segments count only for
tables that can receive them via `table.init`; because the destination range is
not modeled, their functions are table-wide. Declared segments do not populate
a table. Dynamic table writes (`table.set`, `table.fill`, `table.grow`) make
the table unknown, so any matching-signature fork-path target may be reachable.
`table.copy` propagates known and unknown source-table state to the
destination.

This is enough for registered callback paths such as signal handlers, pthread
cleanup handlers, `atexit` handlers, and qsort-style comparators in the current
libc output. The broader "instrument every address-taken function" rule from
the original C3 plan was not needed for this PR and was not added; K-01, K-02,
K-04, and K-07 cover the current behavior.

## Checkpoint coverage

The checkpoint seed reaches almost every function of a large program: any
function that can make a syscall can be live at a syscall return. A machine
checkpoint does not need every syscall return. It waits until every thread
idles, so it needs only the frames of the stacks a thread idles on.
`crates/fork-instrument/src/streaming/checkpoint.rs` selects those frames,
and the instrumenter adds the checkpoint closure only where it meets them.
The fork closure keeps its sinks.

**Selection.** The call graph holds direct calls, indirect calls the compiler
facts resolve to at most 8 targets (same-signature table members without
facts), every indirect call in a thread root with all its targets (the
dispatch that picks the thread's body, such as `QThread::run`), and the C
runtime's call from `__libc_start_main` to `main`. Calls into a registered
signal handler are not edges. Functions whose every path ends in process or
thread exit are removed, `__pthread_exit` by name: its loop over the cleanup
handlers, which can park, would otherwise read as a wait loop, and the walk
below a park function would follow a cancellation through every handler. The
park functions are the blocking calls a thread idles in (`poll`, `ppoll`,
`select`, `epoll_wait`, `nanosleep`, `read`, `accept`, `wait4`,
`sigsuspend`, ...), and `__pthread_cond_timedwait` below a thread root. The
roots are `_start`, musl's thread entries `start` and `start_c11` (the host
calls one for each new thread, and it calls the start routine), and every
`pthread_create` start routine the facts name. The facts bind the thread
entries to musl's source file; without facts, their names find them. From
each root:

1. the entry segment follows calls outside wait loops, up to 8 calls deep,
   through functions that can reach a park function (a wait loop is a loop
   with a call that can reach one);
2. the descent follows each call inside a wait loop of the entry segment to a
   park function, along paths at most one call longer than the shortest;
3. below every park function, the frames down to `kandelo.checkpoint.v1.__kandelo_checkpoint_unwind_v1`
   are added.

Then every selected function without a call a checkpoint can unwind through
is dropped, until none is left: a function needs a direct call into a
selected function or the checkpoint import, or an indirect call. The entry
segment stops 8 calls deep, so its last functions can have no selected
callee. No covered stack holds such a frame, and the activation planner has
no call to record it at (`less`'s `twalk`, whose only callee `walk` is not
selected, failed with `activation has no ordinary call landings`).

The selection decodes each body once into a summary of its calls and
structured control. The facts it uses come from a private facts store of
their own, the same relations the sink analysis reads.

**The instrumented set.** With a selection, the fork closure is computed from
the fork seeds only, and the sink analysis reduces it as described in the
next section. The checkpoint closure (every seed) then adds its covered
functions and the checkpoint import. A sink never removes a covered frame:
a restored checkpoint returns through every frame, so a fork boundary does
not stop a checkpoint unwind. The host's `env.__wpk_fork_boundary` throws
the unwind tag during a checkpoint capture, and the covered callers above
the boundary record their frames.

The whole checkpoint closure stays instrumented, without fork sinks, and the
answer is always 1, when:

- the module has no name section, so no park function can be found. A
  recipe that runs its own `wasm-opt` before instrumenting drops the names;
- the instrumented set holds 90% or more of the checkpoint closure's
  operators. The token code then costs more than the uninstrumented frames
  save (bash, vim and php);
- the call summaries exceed the program metadata budget;
- the module is a side module, or `--no-sinks` is set.

In that case the `kandelo.checkpoint.v1.__kandelo_checkpoint_covered_v1` import stays in the
module, and the host answers 1.

**The run-time check.** `crates/fork-instrument/src/streaming/checkpoint/cover.rs`
rewrites the original module before activation planning. A covered function
reads the exported global `__kandelo_checkpoint_cover_v1` into a local at entry and
clears it; before a call to a covered callee it writes that local back (for
an indirect call, only when the table slot holds a covered function; one
generated test per table compares the slot). Each call to the import
`kandelo.checkpoint.v1.__kandelo_checkpoint_covered_v1` becomes the calling frame's local, or 0
in an uncovered frame. The host writes 1 into the global before it enters
`_start` or a thread entry. An uncovered `_start` or thread entry clears the
global at entry, so the host's 1 never reaches a covered function below an
uncovered frame. The local is an ordinary source local for the activation
planner, so a rewound frame restores it with its other locals. The rewrite
keeps every source function, global and type index and adds no tail call,
so the plan carries over to the rewritten module; its bytes go to a private
spool file.

libc takes a checkpoint only when the answer is 1; otherwise the request
stays pending, and the freeze sweeps parked syscalls again every 50 ms until
every thread unwound or the freeze timed out. A thread that idles on an
uncovered stack therefore makes the freeze time out: the truthful failure. A
thread or process on its way out runs uncovered to its end; the freeze stops
waiting for it and reads the machine without it, and the kernel keeps the
exit for the parent. Only one that ends after it unwound fails the freeze,
because its frames were already counted.

## Fork sinks and compiler facts

The closure above is the conservative fork path. By default the instrumenter
then reduces it with a sink analysis (`crates/fork-instrument/src/streaming/sink/planner.rs`):
a function whose fork child can never return to its caller (it calls `_exit`
or `exec*`) is a boundary; the parent's unwind stops there and the callers
above it stay uninstrumented. `--no-sinks` keeps the full closure. The
design and its measurements are in
[`plans/2026-10-02-fork-sinks.md`](plans/2026-10-02-fork-sinks.md).

The analysis resolves each `call_indirect` in one of two ways.

- **With compiler facts.** The SDK's KandeloCallTypes clang plugin writes,
  per object, a text description of the object's functions and call sites
  (CFI type ids, virtual-call slots, function-pointer conversions, untyped
  pointer flow per slot, `pthread_cleanup_push` pairs, `jmp_buf` identity,
  each unit's aliasing mode) into a custom section named `kandelo.calltypes`.
  wasm-ld concatenates those sections in input order, so the linked module
  carries one section made of per-object chunks. Large chunks use lossless
  zlib frames; the reader decodes one chunk at a time before parsing the
  same format-5 records. Plain and framed objects may be linked together.
  The framing and expansion limits are specified in
  [the SDK guide](sdk-guide.md#compiler-facts-for-fork-instrumentation).
  The link also records
  `kandelo.calltypes.code-sha256`, the SHA-256 of the code section payload
  (from the function count to the section end). The instrumenter uses the
  facts only when that hash matches the code it receives; a tool that
  rewrites code after linking (a `wasm-opt` run in a package build, for
  example) keeps unknown custom sections but changes the code, and the facts
  would then describe the wrong functions. A mismatch or a missing hash
  prints one line and falls back to the analysis without facts.
- **Without facts**, call sites match by Wasm signature (plus the musl
  registry, parameter and constant-slot refinements). In rewritten code,
  the musl registry and thread-cancellation refinements are off. They take
  a function that is missing by name, such as `pthread_atfork` or
  `pthread_cancel`, as proof that nothing registers a callback or cancels a
  thread. That holds only in the code the linker wrote: `wasm-opt` can
  inline the function into its caller and remove it, and a callback that
  forks would be missed. The instrumenter counts code as the linker's only
  when `kandelo.calltypes.code-sha256` matches it.

Facts are bound to functions without a linker map. Objects keep their order
on both sides, so each module function is matched, in index order, to a
same-named definition in the current or a later chunk; inside one chunk
functions match by name, because clang does not emit a file's functions in
the order the plugin lists them. Names that are unique on both sides anchor
the alignment. With link-time optimization the linker writes the chunks, one
for each module it generates code for, and a function it renamed carries its
linked name for this match and its source name for the rules
([Facts and link-time optimization](sdk-guide.md#facts-and-link-time-optimization)). The name section holds demangled names only, so one name can
stand for several definitions: a C++ constructor's or destructor's complete-
and base-object variants in one object, or same-named file-local functions
(including linkonce copies) in several objects between two anchors. Such a
function is bound to all of them and the analysis uses the union of their
facts (call sites of every variant whose indirect-call signatures match the
body, every variant's type ids, no registry-hub rule), never a guess by
order. A pair whose Wasm parameters cannot be the wasm32 lowering of the IR
parameters (equal count, or extra `i32` for a variadic tail or a 128-bit
result pointer and `i64` pairs for 128-bit values) is not bound.
Definitions the link removed are skipped. Functions with no binding
(linker-synthesized code, objects built without the plugin) are analysed
without facts: their own indirect calls and their use as targets match by
Wasm signature.

Known gap: a function-pointer conversion made inside an object without facts
is invisible to the type rules. If such an object takes the address of a
function defined in an object with facts and calls it through another C
type from a site that has facts, that edge is missed. The research results
were measured with this same per-function fallback; falling back for the
whole module whenever any object lacks facts would close the gap at the cost
of the precision. Which objects lack facts is reported by `--sink-report`
(`bound` against `defined`).

The rules applied with facts: exact CFI type matching except for functions
the source converts, puns or passes through untyped pointers to another
function type; C's effective-type rule in units compiled with strict
aliasing; the musl and libc++ callback registries; `pthread_cleanup_pop`
running only its own scope's handlers; calls through a `sigaction()`
old-action global dispatching only registered handlers; and per-buffer
`longjmp` targets.

Which analysis runs:

| Module | Analysis |
|---|---|
| wasm32 main module, `kernel.kernel_fork` entry, facts with a matching hash | with facts |
| main module that cannot dlopen, facts absent, unsupported, unhashed or stale, or wasm64 | without facts |
| main module that can dlopen, no fork entry, `--side-modules=traced-entries` | none needed: no function made resumable (`no-fork-entry`) |
| main module that can dlopen, no usable facts, or no fork entry with `assume-all-entries-fork-returning` | none (full closure) |
| side module (`dylink.0` or `--entry env.fork`) | none (full closure) |

A main program that can dlopen but has no fork entry needs no analysis
under the default `traced-entries`: no function in it can fork, and the
hosts bind a side module's `env.fork` to the program's
`__kandelo_fork_unavailable`, which only fails with `ENOSYS`. (They refuse
the module in a program linked before that export existed.) So no
main-program frame can be on a fork path, and the instrumenter makes no
function resumable. It still emits module state, which owns the
activations of fork-instrumented side modules, and in a program that
imports `kernel.kernel_clone` it emits the table barriers too: each
pthread Worker has its own function table, and the barriers reconcile it
before an indirect call can reach a function another thread mapped. A
program that cannot start threads runs on one Worker, whose table the
loader writes directly, so its indirect calls get no barrier. Each
barrier is a load, a compare and an untaken branch written in place before
the indirect call ([Inline table guards](#inline-table-guards)). On a
`qsort` benchmark it cost 4-9% over an uninstrumented build across Node and
the three browsers.
It also rewrites historical loader imports and records the fork metadata.
The package installer's `auto` policy therefore instruments every
executable that imports the module mapper, with or without the fork
entry. The hosts refuse every mapping in an uninstrumented program that
imports `kernel.kernel_clone` (`refuses_libraries` in
`crates/wasm-artifact/src/loading.rs`): a thread there would call an empty table slot.
The mapper answers with `EOPNOTSUPP`, and `dlerror()` reports that the
threaded program lacks table barriers.

The linker keeps the fork entry in a program that can map modules only when
the SDK driver passes `--kandelo-fork-for-plugins` (an executable linked
with `-ldl`) and no later `--no-kandelo-fork-for-plugins` cancels it;
threads alone do not keep it. With that option, or with
`--kandelo-threads-for-plugins` (an executable linked with `-pthread`), or
for an executable linked against a library that calls `dlopen`, the
linker also keeps `pthread_create` for plugins that start threads. Compilers that launch their tools with
`posix_spawn` and can load plugins, such as clang and rustc, land here:
LLVM's CMake links with `-ldl`, so the clang recipe passes the negation. The hosts infer this role from the main program itself: it is
fork-instrumented and imports no `kernel.kernel_fork`
(`role` in `crates/wasm-artifact/src/loading.rs`). They then own side
activations without fork, so fork-instrumented side modules load with
inert instrumentation and uninstrumented ones load as before.

A main program that can dlopen and has the fork entry is analysed with facts
too. In such a module
every function export is a possible target of indirect calls through
`__indirect_function_table`, even with no element segment naming it:
`dlsym(RTLD_DEFAULT, name)` and a side module's `GOT.func` relocation
append the export to that table at run time (`symbolAddress` in
`host/src/dylink.ts`). Otherwise a call through such a pointer would have
no targets, would be treated as never returning, and the frames above a
later fork would not be instrumented. What the module may assume about
side modules is
chosen with `--side-modules`:

- `traced-entries` (the default). The analysis treats a side module as
  entering the main program only through its imports (an `env` function or
  a `GOT.func` slot). A main-program call through a pointer that may reach
  a side module still returns normally and may throw, but no fork child
  returns through it, so it does not by itself keep its callers
  instrumented. A function whose fork child can return to a caller is
  *fork-returning*; it stays instrumented in the callers' frames. The
  instrumenter records the main module's side of that assumption in a
  `kandelo.wpk_fork.dlopen_contract` custom section: the exported
  fork-returning functions, and whether any fork-returning function is in
  the indirect-call table (`address-taken`). At `dlopen` both hosts read the
  section (`crates/wasm-artifact/src/loading.rs`) and refuse, with a
  `dlerror()` message naming the import, a side module that imports a
  fork-returning function, or any side module at all when a fork-returning
  function's address is taken (a side module could then reach it through a
  function pointer the analysis never saw). The refusal is the real
  boundary: the main program was compiled to fork correctly only from the
  calls it could see. Refusing every side module would take `dlopen` away
  from a program that has it, so when the analysis finds an address-taken
  fork-returning function the instrumenter prints one line and plans that
  module for `assume-all-entries-fork-returning` instead.
- `assume-all-entries-fork-returning`. Any indirect call may enter a side
  module whose fork child returns anything, so every function whose fork
  path can pass through a side module stays instrumented and is never a
  boundary. The contract section says so and the hosts impose no
  restriction. Use it for a program that must load arbitrary plugins.

Missing or mismatched code hashes, unsupported facts formats, and modules the
sink planner explicitly cannot model allow analysis without facts. Malformed
bound facts, exceeded resource budgets, and SQLite or temporary-file failures
fail instrumentation; the error identifies the temporary directory. The
`kandelo.calltypes` and `kandelo.calltypes.code-sha256` sections are removed
from every output, including a module the instrumenter otherwise returns
unchanged.

Flags:

- `--no-facts` selects analysis without compiler facts. Use it for
  diagnosis or when the recipe intentionally plans from rewritten Wasm.
- `--require-facts` requires that the instrumentation plan use compiler facts
  and that the facts bind to at least one linked function.
- `--no-effective-types` applies C's effective-type rule nowhere.
- `--side-modules=traced-entries|assume-all-entries-fork-returning` (above).
  When the module can dlopen but the analysis that honours `traced-entries`
  cannot run (no usable facts, `--no-sinks`), the instrumenter says so on
  stderr and instruments for every side-module entry.
- `--sink-report` (hidden) prints which analysis decided (`source\t<closure|builtin|facts|no-fork-entry>`),
  the facts' coverage, and the instrumented set and boundaries as
  `A\t<name>`/`B\t<name>` rows.
- `--explain FUNCTION` (hidden, with `--sink-report`, repeatable) adds the
  shortest call chain from FUNCTION to the fork entry, one
  `W\t<function>\t<step>\t<name>\t<edge>` row per step. The edge to the
  next step is `call`, `tail-call` or `indirect`; a function outside the
  instrumented set prints one `not instrumented or not found` row. Use it to
  find the edge that pulls a function into the instrumented set.

When the analysis moved into this crate (#1471) it was checked against the
research tools it replaced, on their research links, with the per-object
facts concatenated in link order into the section. The tools and that
comparison harness were removed afterwards; they remain in git history at
a3f0eb448 (`tools/fork-sink-research`,
`crates/fork-instrument/examples/facts_equivalence.rs`). For
foot, git and bash every function's binding is, or (for 141, 51 and 1
functions bound to a union) contains, the research tools' map-based binding,
the exported indirect-call targets, cleanup and `jmp_buf` facts are
byte-identical to theirs, and the instrumented sets and boundaries equal the
research results (4, 25 and 1,912 distinct names). Those research results
assume the dlopen contract (`--side-modules=traced-entries`), which only
bash needs (it can dlopen); with `assume-all-entries-fork-returning` bash
keeps 1,927 of 1,929 functions. Instrumented binaries
built through the SDK with embedded facts have not been run yet.

The file-backed conversion analysis checks fixed-point convergence by
probing the current and previous non-null primary-key sets in both
directions. It does not materialize temporary `EXCEPT` result trees.
Both components of conversion pairs and the separate name relation must
agree before the existing feedback loop can stop. The four-round policy,
conservative target discovery and emitted continuation format are
unchanged. Exhaustive small-snapshot differential tests compare the
indexed query with set difference; schema and query-plan controls protect
its non-null and indexed-probe assumptions.

## Guarantees and non-guarantees

### Guaranteed

- **Call stack.** Every fork-path function's call stack position is
  serialized as a frame (func_index + call_index) and reconstructed during
  rewind. The child resumes at the exact call site from which the parent
  invoked `fork()`.
- **Scalar user locals.** All i32, i64, f32, f64, and v128 locals on the
  fork-path are saved to linear memory at unwind and restored at rewind.
- **Fresh-instance ownership.** Every accepted replay value is either scalar
  activation state in the linked continuation or state rebuilt by an explicit,
  versioned reconstruction owner. Instrumented modules carry
  `FORK_CAP_ACTIVATION_STATE_SAFE`; ABI 43 hosts and artifact guards reject a
  fork-shaped artifact without that capability before execution.
- **Byte-reproducible instrumentation.** Given the same input bytes, CLI
  options, and built tool, separate processes emit byte-identical Wasm.
  Synthetic locals and nested regions are assigned in canonical sequence-ID
  order rather than randomized hash-map iteration order.
- **Mutable scalar globals.** Snapshotted in
  `wpk_fork_unwind_begin` and restored in `wpk_fork_rewind_begin`.
  Includes `__stack_pointer`, `__tls_base`, and any program-declared
  mutable globals.
- **Reference activation state.** Live reference locals, parameters,
  reference call arguments/results, call-ref callees, and operand-stack
  carryovers are represented by typed process recipes and decoded into the
  fresh activation. Definitely-null references consume no recipe entry.
- **Mutable reference globals and tables.** KFMS module-state helpers restore
  reference globals, sparse table contents and length, and passive-segment
  lifetime before frame replay. Process generation fencing keeps pthread
  replicas and late dynamic-link consumers coherent.
- **Exception context.** Frames captured inside a catch handler carry the
  exact dynamic region/arm selector. Scalar tagged payloads occupy an overlaid
  maximum-size tuple; reference/vector payloads and untagged catches use a
  complete-exception recipe. Replay throws inside Wasm so `CatchRef` and
  `CatchAllRef` receive fresh child-instance exnrefs.
- **No stale replay roots.** The instrumenter emits none of the historical
  `_wpk_fork_*ref_stash` tables. Temporary codec slots, retained caught
  exceptions, and anyref transit entries are cleared
  on normal completion, successful replay, abort, process-image replacement,
  and worker teardown.
- **Frame-pressure bounds.** Ordinary reference recipes add no source-function
  local and no bytes beyond the existing 16-byte linked-frame header:
  catch selector and vector ordinal reuse `+8` and `+12`. Catch operand storage
  is colored by maximum simultaneously live type tuple rather than static arm
  count. Generated helper-function locals and the process recipe arena are
  outside every ordinary native activation.
- **Kernel-side-effect calls don't re-fire during REWIND.** Switch-dispatch
  (the only live scheme post-commit-4) skips the body chunks before the
  matching `POST_K` entirely on REWIND, so non-fork-path direct calls
  (`setpgid`, `dup3`, `kill`, `open`, `pipe`, …) and all observable
  side-effect ops in those chunks run exactly once, on the parent's NORMAL
  pass. No per-call or per-op gating is needed.

### Boundaries outside activation replay

- **`makecontext` / `swapcontext` / `getcontext` / `setcontext`.** Userspace
  stack-switching primitives are unsupported and not on any roadmap. See
  [posix-status.md](posix-status.md) for rationale.
- **Host engine proposal support.** The input must be a valid module for both
  the transform's parser and the target Node/browser engine. The ABI does not
  emulate a WebAssembly proposal that the selected engine itself cannot
  instantiate.
- **Stale or incomplete artifacts.** ABI 42 fork artifacts, copied capability
  bytes, malformed recipe metadata, and mixed-version host/module contracts
  fail before execution. They are rebuild inputs, not compatibility modes.

#### Closed since the mega-PR's 2.5/2.6 sub-commits

These were "Not guaranteed" pre-2.5/2.6 but are now absorbed by switch-
dispatch (top-level or nested):

- ~~**Operand-stack carryovers at DirectCall landings**~~ — sub-commit 2.5c
  added per-call carryover spilling at direct fork-path call landings.
- ~~**Multi-value-params Block/Loop/TryTable bodies containing fork-path
  calls**~~ — sub-commit 2.6c added body-input-param prespill so the
  cascading POST_K blocks can re-expose params to inner chunks.
- ~~**Wider carryover shapes at sub-region landings (multi-typed, multi-
  value)**~~ — sub-commit 2.6a's `CarryoverPlan::spill_locals` Vec
  generalised the single-i32 MVP to any number of typed slots.
- ~~**Top-level carryovers with unknown-type producers consumed before the
  fork call**~~ — sub-commit 9-followup generalised the top-level
  analyser to `Vec<Option<ValType>>`, mirroring 2.5c's nested policy.

### Side effects during REWIND — no gating needed

Post-commit-4 (2026-05-14), switch-dispatch is the only live dispatch
scheme. By construction, the body chunks before the chosen `POST_K`
**never re-execute on REWIND** — the function-level `br_table` jumps
directly to the matching post-call block, bypassing every preceding
instruction. This means:

- **Non-fork-path direct calls** in those chunks (libc wrappers for
  `setpgid` / `dup3` / `open` / `kill` / `pipe`, etc.) never re-fire.
  Their kernel side effects happen exactly once, on the parent's
  NORMAL pass. The pre-2.5/2.6 guard-dispatch's `state == NORMAL`
  gate + frame-saved result locals are no longer needed.
- **Observable side-effect ops** (`local.set`, `local.tee`,
  `global.set`, `store` of all widths, `memory.grow` / `memory.fill`
  / `memory.copy` / `memory.init`, `data.drop` / `elem.drop`,
  `table.set` / `table.grow` / `table.fill` / `table.init` /
  `table.copy`, atomic RMW, `atomic.notify`, `throw` / `throw_ref`)
  in those chunks similarly run only on NORMAL.

The pre-2.5/2.6 Phase 4g side-effect-gating machinery
(`emit_gated_side_effect`, `side_effect_shape`,
`emit_gated_non_fork_call`) was deleted alongside guard-dispatch in
commit 4. The historical context — including the
`local.tee` identity-passthrough bug from the popen-class divergence
investigation — is preserved in
`memory/fork-instrument-O2-bug-investigation.md` (external memory).

## Performance envelope

Linked continuations add three imported host calls per saved activation over a
complete fork cycle: reserve and commit while unwinding, then next while
replaying. Each saved activation also carries a 24-byte node header on wasm32
or a 32-byte node header on wasm64, rounded together with the payload to an
8-byte boundary. Each active module continuation uses at least one 64 KiB
page-rounded anonymous mapping; another mapping is added only when the current
chunk cannot hold the next complete node. An individual frame larger than a
Wasm page is allocated in a correspondingly larger page-rounded chunk.

ABORT_UNWINDING adds one i32 local and a result-typed restart-loop guard to each
transformed function, a zero-reservation branch at each fork-path call site,
two control exports, and a 16-byte root-prefix selector. This code executes
only on replay checks or allocation failure; ordinary execution adds the local
and loop structure but does not allocate continuation memory.

The module-format fixed cost is three imports, two abort exports, plus the
24-byte `kandelo.wpk_fork.linked_frames` descriptor and normal Wasm section/name
encoding. The fixed 60 KiB host-reserved control-region geometry remains in
place from ABI 42, but it is no longer continuation capacity: only its anchor
word is used to find the dynamically allocated root chunk.

The ABI 43 deferred-signal request flag occupies the channel header, and the
post-import checkpoint is an ordinary syscall. Neither adds bytes to the
linked continuation, its 16-byte frame header, or an activation payload.

A function with tagged catches uses one function-wide exact-arm selector and
one typed scalar operand union colored to the maximum simultaneously live
payload. The fixed frame header remains 16 bytes, references add no frame
bytes, and additional catch arms do not each allocate a tuple. A scalar catch
payload can still enlarge that function's frame by the maximum live tuple;
activation-owned storage is required for recursion and reentrancy correctness
and replaces the unsafe module-global tuple.

As a narrow size check, instrumenting the P-10 deep-recursion fixture from the
same 27,886-byte raw Wasm produced 50,873 bytes with the ABI 41 instrumenter
and 52,330 bytes with the ABI 42 linked-frame instrumenter: 1,457 additional
bytes (2.86%). This is one small fixture, not a general application-size
claim; the fixed import/metadata cost and the number of transformed call sites
change the percentage substantially between programs.

Using the same dev-shell compiler invocation on 2026-07-21, the current P-10
source produced a 27,608-byte raw module. Commit `a4789e2c6` (linked frames
before abort recovery) instrumented it to 52,052 bytes; ABORT_UNWINDING
instrumented the identical raw input to 58,370 bytes. The recovery state
machine therefore added 6,318 bytes (12.14%) to this instrumented fixture.
P-10 deliberately creates a very large conservative fork-path closure, so this
is a stress-fixture result rather than a general package-size estimate.

Performance comparisons must use the fork-heavy benchmark suites with
`npx tsx benchmarks/run.ts --rounds=3` on both the Node.js and browser hosts.
The suites that exercise fork meaningfully are `wordpress` and
`process-lifecycle`. Do not infer a regression percentage from the
structural costs above.

For the concrete numbers landed by the Phase 7 rollout PR, see Task 15 of
`docs/plans/2026-04-21-fork-instrument-phase-7-rollout-plan.md`. Binary size
for fork-heavy programs is expected to be equal or smaller than under the
prior full-module fork-continuation carve-out (most notably git), since the tool instruments
a tighter reachable set.

## Engine stack depth

Guest Wasm calls run on the JavaScript engine's native stack, not on the C
stack in linear memory, so the depth a recursive guest reaches depends on the
engine's frame size per Wasm activation. Some engine tiers size that frame
from every declared local, live or not (see
[Engine stack depth](browser-support.md#engine-stack-depth) for WebKit's
measured costs), so every local the instrumenter adds to a recursive
function costs depth on every activation. Only functions that a fork can
return or unwind through get those locals. A program with no fork path,
such as the guest D compiler (`sdk/d/README.md`), is left unchanged.

Sharing call operands between call sites ([Frame format](#frame-format))
matters most where the instrumented set is large. Measured on 16 programs
built from their packages on 2026-11-26 (tcl, nginx, vim, bash, git and
`git-remote-http`, sqlite, PHP, php-fpm and five PHP extension modules,
CPython, Ruby), it removed 21% of all declared locals and 4.4% of code
bytes. Programs whose compiler facts narrow the instrumented set to a
handful of functions (git, nginx, tclsh, sqlite) were unchanged. In the
rest, locals fell 15–45%, the 99th-percentile locals per function fell by
about a third, and functions declaring more than 64 locals roughly halved.
A few functions gained locals: their spill had been at least 256 bytes and
went to shadow-stack scratch (see
[Scratch-frame spill storage](#scratch-frame-spill-storage)); smaller
shared spills now fall under that threshold and stay in Wasm locals, as in
vim, where the largest function grew from 100 to 140. On an earlier guest
D compiler instrumented through nearly all of its code, the smallest Node
worker stack that one compile passed with fell from 0.44 MB to 0.36 MB.

### Possible future work: spilling activations off the engine stack

Smaller frames delay an engine stack overflow but cannot remove it: a
recursion deep enough overflows any fixed native stack. The continuation
machinery already serializes a chain of activations into linear memory and
re-enters them, so it could also bound engine stack use. A depth check would
unwind the oldest activations into linear memory before the engine stack runs
out, continue on a fresh engine stack, and replay those activations as the
newer ones return. That would give the same depth on every engine and tier,
limited by memory instead of the engine stack.

It is not implemented. It would need: a cheap depth or stack-remaining
measure at function entry; unwinding that keeps the newest activations
running instead of unwinding to the root; replay that resumes an activation
at its return point with the callee's results; correct interaction with
fork, signals, exceptions, `setjmp`/`longjmp` and threads in the same chain;
and benchmarks for the cost of the entry check on ordinary code. It also
changes the fork continuation contract, so it is ABI surface (see
[ABI versioning](abi-versioning.md)).

## Maintainer notes

### Reasoning about which scheme a function uses

When a real-world program misbehaves during fork, the first triage step is
to identify which switch-dispatch shape the offending function uses:

```bash
wasm-tools print "$BIN" | awk '/^\s+\(func [^;]*main/{found=1} found{print}' | head -200
```

A replay preamble `if (state >= REWINDING) ... end` followed by a `loop`
whose body opens the function's landing blocks means switch-dispatch is
active. A dispatch with several landings is
`block (state < REWINDING; br_if 0) (global.get $_wpk_fork_call_index) br_table`;
a region with one landing instead begins its landing block with
`state >= REWINDING; br_if <landing>`, and a region whose landing has nothing
before it needs no dispatch at all. A historical
`block $unwind_save` followed by per-call `(state == NORMAL || (REWINDING &&
call_idx == K))` if-elses means an old guard-dispatch binary is being
inspected, not current PR output.

To distinguish top-level switch-dispatch from nested switch-dispatch,
look inside the enclosing instructions: nested switch-dispatch emits the
same dispatch shapes inside any
fork-bearing `block` / `loop` / `if` / `try_table`, plus a `select`
rewriting any fork-bearing IfElse's condition afterwards. Impure IfElse
conditions also show a `local.set $cond_swap_local` at the end of the
preceding chunk; pure condition suffixes are replayed at the post-landing
instead. Top-level switch-dispatch has only the function-level dispatch and
never touches a sub-region's body.

Carryover-spilling at a SubRegion landing shows up as a pair of fresh
i32 locals (recorded in the function's frame): the chunk inside `POST_K`
ends with `local.set $spill_local`, and after the enclosing instruction
the post-landing sequence emits `local.get $spill_local` (and, when the
enclosing instr returns an i32, a brief juggle through `tmp_result_local`).

Nested dispatch, carryover and materialization coverage lives in
`tests/streaming_dispatch.rs`, `tests/streaming_frames.rs` and their Node
replay fixtures. Add regressions there or in
`host/test/fork-instrument-coverage.test.ts`
depending on whether the bug is a tool-level transform issue or an end-to-end
host/runtime issue.

### Running tests

Unit tests live in `crates/fork-instrument/tests/`. The default cargo target
in this workspace is `wasm64-unknown-unknown` (from `.cargo/config.toml`),
which cannot build host tests — always pass the explicit host target:

```bash
HOST_TARGET="$(rustc -vV | awk '/^host/ {print $2}')"
cargo test -p fork-instrument --target "$HOST_TARGET"
```

### Running the fuzz gate

The random-WAT fuzzer generates `try_table` programs on a fork path, validates
native output with wasmparser and checks deterministic instrumentation. Node
and browser execution suites separately exercise replay semantics.

```bash
scripts/run-fork-instrument-fuzz.sh                 # default 10 000 iters
FUZZ_RUNS=50000 scripts/run-fork-instrument-fuzz.sh # longer run
```

The script passes `--sanitizer=none` to `cargo fuzz`. On macOS arm64,
cargo-fuzz's default AddressSanitizer deadlocks during init (the malloc
interceptor recurses into ASAN init which holds a spin mutex). The fuzzer
targets validator/semantic divergence rather than memory-safety, so ASAN is
not load-bearing.

### Supporting additional reference state

Do not add a module-static reference stash. A fresh fork child has a new Wasm
instance, table, Store, and exception-tag identity, so a slot number is not a
transferable value even if it happens to fix same-instance recursion.

Support for a new reference shape extends one of two complete designs:

1. Encode every value needed by replay as versioned activation-owned bytes in
   the linked continuation, then reconstruct the reference deterministically
   in the child.
2. Name an explicit host reconstruction owner, version its recipe, and prove
   Node, browser, pthread, and side-module parity.

Add a positive fresh-instance replay test that would fail if the parent
module's globals or tables were consulted, plus malformed/version-mismatch
tests for the ownership contract. A valid source shape is not converted into
an instrumentation rejection merely because its reconstruction provider is
new work. Update the capability contract and bump the ABI if the accepted
artifact surface or reconstruction format changes.

### Extending side-effect coverage

There is no live side-effect gating path after guard-dispatch removal. If a
new wasm opcode can appear before a fork-path call, add coverage that proves
the containing switch-dispatch shape skips that opcode on REWIND. Existing
examples are the S-01..S-08 host fixtures plus the WAT-level table-operation
tests in `crates/fork-instrument/tests/coverage_wat.rs`.

### Fork from a tagged catch

`Catch` arms unwrap the thrown exception's operand tuple at handler entry.
`CatchRef` arms additionally push an instance-local exnref. Neither reference
identity nor module scratch is available in a fresh child, so both forms replay
from activation-owned selectors and typed recipes.

The implementation adds that path without accessing continuation memory during
ordinary catch execution:

1. **Static discovery (`NativeCatchPlan::discover`).** Walk each fork-path function
   and collect every `Catch`, `CatchRef`, `CatchAll`, and `CatchAllRef` arm's
   tag when present, target label, exact catch-list index, kind, and operand
   types. Legacy `try` handlers are normalized to the same modern-EH control
   representation. This plan has no runtime addresses or activation state.
2. **Activation allocation.** Allocate one function-wide exact-arm selector
   and a typed operand-scratch union sized by maximum simultaneous use.
   Scalar `CatchRef` forwarding uses one short-lived nullable exnref scratch;
   complete-exception arms retain only the liveness-colored recipe roots
   required at a fork landing.
3. **Frame ownership.** Header word `+8` stores the selector. Scalar payload
   types overlay one maximum-size frame range; reference/vector payloads are
   edges in the process recipe graph. Each recursive or reentrant activation
   therefore owns a distinct recipe without cost proportional to static arm
   count.
4. **Capture.** A generated block records the incoming tuple or complete
   exception and exact selector, then restores the original handler stack.
   Short-lived forwarding scratch is cleared before user code; retained recipe
   roots are cleared by transaction completion or abort.
5. **Replay.** The catch emitter dispatches on the restored selector.
   Scalar arms push their tuple and execute `throw` with the original tag.
   Complete-exception arms materialize and throw inside Wasm. The original
   clause then reconstructs its payload and, for reference clauses, a fresh
   child-local exnref. An unknown selector traps instead of consulting old
   instance state.

The lifetime boundary is load-bearing: a catch can run before any fork or
after a prior continuation has been released. Its normal capture path must
therefore never dereference `_wpk_fork_buf`.

C-08/C-09 verify the transformed funcref/externref catch shapes. The Node
`catch-ref-fresh-worker` test and Chromium continuation gate additionally
execute non-null funcref and nullable externref payloads through `CatchRef` in
new process Workers; the child calls the reconstructed funcref and receives a
fresh child-local exnref. The module-exception and GC-codec suites
separately cover vector payloads. Together these gates prove that catch operands use typed recipes
rather than being misclassified as scalars or placed in a module-static table.

## See also

- [architecture.md](architecture.md) — overall kernel / host / user-program
  separation.
- [abi-versioning.md](abi-versioning.md) — why the `wpk_fork_*` export names
  and save-buffer layout are covered by `ABI_VERSION`.
- [posix-status.md](posix-status.md) — per-syscall support, including the
  `ucontext` family's unsupported status.
- [porting-guide.md](porting-guide.md) — how to compile programs against the
  SDK; `wasm-fork-instrument` is invoked automatically by build scripts.
- [`plans/2026-04-20-fork-instrumentation-design.md`](plans/2026-04-20-fork-instrumentation-design.md)
  — the originating design discussion, including alternatives considered.
