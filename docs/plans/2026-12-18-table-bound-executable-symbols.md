# Bind executable symbols through table slots

**Status.** Design for maintainer review, with a prototype to follow.
Starting point: `develop@253140830a`. This extends
[process-owned dynamic loading](2026-11-25-process-owned-dynamic-loading.md).
That design already gives every dynamic symbol of an executable a
canonical table slot. This change makes the slot the only way a side
module reaches those symbols, and stops exporting them as Wasm.

## Problem

Under `-rdynamic` an SDK executable exports every default-visibility
symbol twice. Each one has a row in the dynamic symbol index, which holds
a table slot or address, and each one is also a Wasm export. The guest
loader resolves through the index. The host then binds a side module's
import by looking up the export name on the provider's instance, and
checks that the export matches the slot.

Engines pay for each export in every instance. V8 creates a JS function
for every exported function when the module is instantiated, whether or
not anything reads it. Each of those functions also takes an entry in the
JS dispatch table, which has room for about 16.7 million entries and is
shared by the whole process, so every Worker in a renderer or a Node
process draws on the same table.

Every guest process and every guest thread instantiates its program, so
`spidermonkey-node` is instantiated once per guest thread. The
`spidermonkey-node.wasm` built on 2026-12-03 has:

| | Count |
|---|---|
| Exports | 67,962 |
| Exported functions | 56,175 |
| Exported globals | 11,781 |
| Index rows | 61,525 (56,138 functions, 5,373 data, 14 TLS) |
| Main table segment entries | 69,689 |

The main table segment is the passive segment that bootstrap installs.
Measured effects:

- **Dispatch-table exhaustion.** Each guest node runs 14 to 18 Worker
  instances, so a browser tab holds about 14 concurrent guest nodes. Node
  core's `sequential/test-util-debug` needs 20, and the renderer crashes.
- **Heap cost (synthetic module).** The probe module has 60,000 functions.
  With all of them exported, each Node instance costs about 24 MiB of JS
  heap, and Node runs out of heap after about 150 instances. With the same
  functions placed only in an active table segment, an instance costs
  about 4 MiB and 400 instances fit.
- **Engine behaviour (same probe).**
  - Chromium's renderer crashed at 203 exporting instances spread over
    8 Workers. It created 400 table-only instances without failing.
  - Firefox and WebKit created 400 of each kind. The 400 exporting
    instances took about 3 seconds to create; the table-only ones took
    about 1 second.

The run is in
`.context/node-core-b6/chunks/values/runs/table-bound-symbols/`.

Exports are not the only per-instance function objects. When the host
registers a fork-instrumented instance, `ForkFunctionCatalog.register`
reads every entry of the instance's fork function catalog. The catalog
holds every original function, so this creates a JS function for each one.
`spidermonkey-node`'s catalog has 92,556 entries. In one measured Node
instance:

| | Heap |
|---|---|
| Instantiation | about 30 MiB |
| Reading the catalog | 11.3 MiB more |

The catalog is a superset of the exported functions, so removing exports
alone would leave V8's dispatch-table use unchanged for fork-instrumented
programs. The catalog must also be read lazily.

## Decision

An executable that links the dynamic symbol index puts its dynamic
symbols in the index and in table slots, and no longer makes them Wasm
exports. These are the symbols selected by `-rdynamic`,
`--export-dynamic` or default visibility. The guest loader already writes
each function's canonical slot into the binding row. The engine adapter
binds a direct import to the function in that slot (`table.get(slot)` on
the JavaScript hosts) instead of to an export found by name.

Kept as Wasm exports:

- **Explicit requests:** `--export=<name>`, `--export-if-defined`,
  `__attribute__((export_name))` and linker `forceExport`. This covers
  `_start`, `__heap_base`, the stack and TLS exports the SDK driver adds,
  `__wasm_thread_init`, `__abi_version` and the shadow-stack guard set
  (`loader_v1::PROGRAM_EXPORTS`).
- **Fork exports:** fork instrumentation's own exports (`wpk_fork_*`,
  table catalogs, control exports), and `fork` when plugins may call it.
- **Engine-level exports:** memory, `__indirect_function_table`
  (`--export-table`), globals such as `__stack_pointer`, and the
  exception tags `__cpp_exception` and `__c_longjmp`. The index has no
  rows for globals or tags, and a tag cannot live in a function table;
  the host takes the main module's tag as the process tag identity.
- **Private names** the index leaves out: `_start`, `__wasm_*`,
  `__wasm_posix_*`, `__kandelo_*` and `wpk_fork_*`.

Dropped: every function and data symbol that has an index row and is
exported only because of `--export-dynamic`. Data symbols already resolve through the
index's addresses, so dropping their global exports removes about 11,800
more per-instance objects from `spidermonkey-node`.

An executable without the index (no loader, no `__start_kandelo_dynsym`)
keeps today's exports. Nothing else could reach those symbols.

## Why this is safe

- **Same function object.** In V8, SpiderMonkey and JavaScriptCore,
  `table.get(slot)` and the export are the same JS object. The probe
  checks this, and it matches the identity check the host already applies
  to every binding (`getTableEntry(table, address) !== target`). An import
  bound from the slot is therefore the same direct Wasm-to-Wasm call as
  today. In the probe's 30-million-call loop, the slot-bound import ran as
  fast as the export-bound import in every engine.
- **Liveness and slots are unchanged.** The lld patch already adds every
  indexed function to the element section, so dropping the export removes
  no code and no slot.
- **Fork instrumentation sees the same entry points.** The instrumenter
  treats functions that are exported or referenced from an element segment
  alike, as functions that can be entered from outside their caller
  (`docs/fork-instrumentation.md`, resume thunks). Indexed functions are
  already in the element segment, so the set of entry points does not
  grow. On node the prototype has 64,323 resume thunks against 64,324 with
  hidden Rust symbols alone.
- **The dlopen contract stays sound.** `kandelo.wpk_fork.dlopen_contract`
  lists the fork-returning functions that are exported, and records
  whether any fork-returning function is address-taken. Moved symbols drop
  out of that list. Each one still has a table slot, so it counts as
  address-taken. If one of them is fork-returning, the instrumenter
  already plans the program for `assume-all-entries-fork-returning`, and
  the host refuses nothing by name. Under `traced-entries`, no moved
  symbol is fork-returning, so the list loses no name the host checks.
  Node already uses `assume-all-entries-fork-returning`; its list shrinks
  from 25,049 names to 35.
- **Lookup is unchanged.** `dlsym` already reads the index in guest memory
  and makes no host call.

## Changes

1. **Linker (`sdk/lld/0001-kandelo-dynamic-symbol-index.patch`).** A new
   `--kandelo-table-bound-dynsym` option: when the executable index is
   reserved, a symbol that gets an index row and is not
   `isExportedExplicit()` gets no Wasm export. Row selection, slots and
   liveness are unchanged. The option is refused with `--shared`.
2. **SDK driver (`crates/kandelo-cc/src/flags.rs`).** Pass the option on
   every executable link. A link without the index is unaffected.
3. **Engine adapter (`host/src/worker-main.ts`, `guestModuleBindings`).**
   When the provider is the executable, bind a direct import to the
   function in its row's slot. The executable's slots come from its own
   element segment: bootstrap installs them before any module is mapped,
   and in a fork child the table-baseline export does (change 8). Side
   providers keep their current path, because a fork replay reattaches
   them before their slots are restored. So does an executable linked
   before this change, in a fork child: it has no table-baseline export,
   so its slots are still empty there, but it exports every dynamic
   symbol. `forks from a current plugin loaded by a previously built
   executable` in `host/test/process-dynsym.prototype.test.ts` covers that
   case with an executable built by develop's SDK.
4. **Host symbol map (`host/src/worker-main.ts`, `globalSymbols`).** No
   change. On the guest-loader path it supplies only `PROGRAM_EXPORTS`,
   which stay exported. The full map serves the ABI-56 host loader, and
   the SDK refuses links that mix that loader with the new one.
5. **Build check (`tools/xtask/src/side_module_imports.rs`,
   `missing_exports`).** Accept a symbol that the program either exports
   or lists in its index, which is the program's own `kandelo_dynsym`
   data segment.
6. **Lazy function catalog (`host/src/fork-function-catalog.ts`).**
   Keep each catalog table and read an entry when a replay decodes it.
   Build the inverse map, which reads every entry, only when a capture or
   a table journal first encodes a function. Only the Worker that forks
   or journals pays for it. This needs no ABI change and helps on its own.
7. **Lazy resume table (`host/src/fork-replay-events.ts`,
   `ForkResumeTable`).** Registration reserves each activation's resume
   slots and keeps its catalog table, without reading an entry. A slot is
   filled, in every mirrored table, when replay first selects its
   function. Reading every thunk at registration made a JavaScript
   function object, and a V8 dispatch-table entry, per thunk per
   instance: 64,323 thunks and 18.7 MiB of heap for one node instance,
   repeated in each thread's Worker. With about twenty guest nodes the
   process-wide dispatch table ran out. Like change 6, this needs no ABI
   change and helps on its own.
8. **Fork child table baseline (`crates/fork-instrument`, bootstrap).**
   A fork child maps its side modules before it restores tables, so the
   executable's slots are empty when side modules bind to them. The
   instrumenter already generates a helper that applies only the table
   baseline, and fork restore calls it; a done flag makes later calls do
   nothing. Export it from executables as
   `wpk_fork_module_table_baseline`. The child calls it after
   instantiation and before re-mapping side modules. Side modules do not
   get the export: the host publishes every unclassified side-module export
   into the process table.
9. **Other engines.** A Wasmtime or other non-JavaScript adapter reads the
   function in the slot the same way (`Table::get`). No adapter needs to
   look up dynamic symbols by name.
10. **Docs.**
   - `docs/sdk-guide.md`: the dynamic-loading section, plus a note that
     `-rdynamic` no longer produces Wasm exports, so embedders that need
     an export must use `--export`.
   - `docs/architecture.md`: dynamic loading.
   - `docs/fork-instrumentation.md`, if the comparison changes anything.
   - The process-owned loading plan's "Preserve the Wasm exports" sentence
     is a historical record and stays as written; this note supersedes it.

## Versioning

Moving a symbol from an export to a table slot changes the program's
exported interface, which is ABI surface. A host older than this change
looks the symbol up by name, finds no export, and fails the load with "has
no callable provider". The failure is loud, but it happens at `dlopen`,
not when the program starts.

Decided 2026-12-19: a new extension version, `kandelo.loader.v2`, with
v1 kept for existing artifacts. An older kernel rejects a v2 executable
at `posix_spawn` with `ENOEXEC`, as the loader cutover did. Only
loader-capable executables need a rebuild, and no `ABI_VERSION` bump is
needed.

### `kandelo.loader.v2`

The import is `kandelo.loader.v2.__kandelo_map_module_v2`, with v1's
signature, actions 1 to 6 and request words. It differs from v1 in three
ways:

1. **Executable symbols come from the index only.** A v2 executable is
   linked with `--kandelo-table-bound-dynsym`, so its dynamic symbols
   have index rows and no Wasm exports. The host binds an import that
   the executable provides to the function in the row's slot. It never
   looks an executable symbol up by export name.
2. **Inspect rows name their import module.** Each row is the kind, then
   the module (`u32` length plus one, bytes, NUL), then the name. Rows
   cover `env`, `GOT.func` and `GOT.mem` as in v1, plus function imports
   from any module that is neither `env`, `GOT.*` nor a `kandelo.*`
   extension. The host supplies those extension modules itself, as
   before.
3. **Libraries can declare the import modules they provide.** The
   symbol index gets a second format, `KDS2`. Its fourth header word,
   reserved in `KDS1`, is the byte offset of a provided-module list: a
   `u32` count, then NUL-terminated names. lld writes `KDS2` only for a
   link given `--kandelo-provide-import-module=<name>`. Every other link
   still writes `KDS1`, so a v1 libc keeps reading side modules that
   declare nothing. For a row from module `M` other than `env`, libc
   searches as it does for `env`: the executable, then `RTLD_GLOBAL`
   modules, then the module's own scope. It only considers libraries
   whose index lists `M`. An unresolved strong row fails `dlopen` and
   names `M` and the symbol. N-API is the first use: `spidermonkey-node`
   links with `--kandelo-provide-import-module=napi`, so stock Node
   headers and node-gyp work unchanged.

A program imports exactly one loader version. The kernel and host refuse
a program that mixes v1 and v2, as they already refuse ABI-56 mixed with
v1. Everywhere that detects the loader by the v1 import name also accepts
v2: the lld patch's fork export and liveness rules, the SDK driver's
plugin-host selection, the fork instrumenter's call graph and the
side-module build checks.

The host serves both versions. A v1 executable keeps export binding,
including in a fork child, where its slots are still empty when side
modules are re-mapped. **Removal condition for v1:** remove it once no
supported package artifact imports `kandelo.loader.v1`. A check over
the package index will report the remaining v1 importers.

## Side modules

Side modules link with `--export-all` and are instantiated once per
Worker, so their exports cost the same way. They are much smaller: a
typical addon or PHP extension has hundreds or a few thousand symbols, not
tens of thousands. Their exports also serve the side module's own
activation and fork replay ("side-export publication must recreate the
same index"). Leave them for a follow-up that measures the largest real
plugins first.

## Independent: hidden Rust symbols

About 22,000 of `spidermonkey-node`'s exports are internal Rust symbols
from `kandelo-ffi-adapter`, which links `fork-instrument` and its
dependencies (wasmparser, wasm-encoder, gimli, rusqlite, rustix,
serde_json, std). The Kandelo Rust targets leave Rust symbols at default
visibility, so `-rdynamic` exports them. Setting `"default-visibility":
"hidden"` in both target specs hides them. `#[no_mangle]` and `extern
"C"` items stay default-visible. Upstream targets keep Rust's
interposable default. Kandelo can hide them because its targets build no Rust
`dylib` or proc-macro, so a Rust-ABI symbol has no consumer outside its
own module. This lands separately and needs no version change.

## Prototype and measurements

- **All changes above** on one branch.
- **Programs.** `spidermonkey-node` with one native addon (the
  node-native lifetime tests), plus the existing loader fixtures: the
  dependency, fork-in-plugin, pthread-dlopen and grouped side-module
  tests.
- **Per program, before and after:**
  - export count and index row count;
  - JS heap per instance on Node;
  - how many concurrent guest nodes fit in Chromium (test-util-debug);
  - instantiation time on Node, Chromium, Firefox and WebKit;
  - fork-instrumentation facts and fork-path set size, plus link time.
- **Engine checks.** Direct-call speed of a slot-bound import in all four
  engines.
- **Suites.** The Node and browser loader suites, the Sortix loader cases,
  `./run.sh test browser-memory`, and the node core survey's
  `test-util-debug`.

### Results on node (2026-12-18)

`spidermonkey-node.wasm`, wasm32, from three builds: develop, hidden Rust
symbols only, and hidden Rust plus this design. Probes and logs are in
the campaign's retained context (`runs/table-bound-symbols`).

| | develop | hidden Rust | + table-bound |
|---|---|---|---|
| Size | 129.8 MB | 114.3 MB | 109.9 MB |
| Defined functions | 159,228 | 143,432 | 143,430 |
| Function exports | 57,736 | 35,352 | 81 |
| Global exports | 11,785 | 11,695 | 1,013 |
| Resume thunks | 71,336 | 64,324 | 64,323 |
| dlopen contract | 5.3 MB | 1.8 MB | 1 KB |

Per instance on Node 24, V8 heap after GC, in MiB:

| | develop | hidden Rust | + table-bound |
|---|---|---|---|
| Instantiation | 30.3 | 24.3 | 11.9 |
| Reading every function-catalog entry | 11.4 | 13.3 | 22.0 |
| Reading every resume thunk | 20.7 | 18.7 | 18.7 |
| Total on develop's eager host | 62.4 | 56.3 | 52.6 |

Reading the function catalog costs more as exports disappear, because
exports had already created most of those function objects. The lazy
function catalog (change 6) reads entries only in a Worker that captures
or journals, and the lazy resume table (change 7) reads only the thunks
of the frames a fork child restores. With all three changes, an instance
that never forks pays only the 11.9 MiB, against 62.4 MiB on develop.

Each entry read also takes a V8 dispatch-table entry, which every isolate
in the process shares. A guest node runs 14 to 18 instances, one per
thread. With all of these changes, 19 concurrent guest nodes (the
`sequential/test-util-debug` shape) complete on the Node host; before the
lazy resume table they exhausted the dispatch table.

### Native addon

A minimal N-API addon (`napi_create_function`, `napi_create_string_utf8`,
`napi_set_named_property`, `napi_throw_error`), built with the SDK as a
fork-instrumented side module, loads in a guest node, returns its
string, raises its JavaScript error, and loads again in a spawned child
node. Both the develop node and the table-bound node pass with the
prototype host.

Building it exposed a gap that predates this design. Node's own headers,
on `__wasm__`, declare every N-API function with
`__attribute__((__import_module__("napi")))`, and Kandelo's loader binds
only `env` and `GOT.*` imports. An addon built with the stock headers
fails at instantiation (`Import #9 "napi": module is not an object or
function`) on develop and on the prototype. The probe overrides
`NAPI_EXTERN` to import from `env`.

Decided 2026-12-19: a library may declare the import modules it
provides. The `spidermonkey-node` package declares `napi` at link time,
and the loader binds a side module's `napi.*` imports from a library
that declared that module. If none did, loading fails as it does now.
Any loaded library may declare, so a future `libnode.so` works without
another loader change. This rule ships in the same versioned loader
contract as the table-bound binding above. The supported path to test
and document is `npm install` running node-gyp with the in-Kandelo
clang. emnapi-style `wasm32-wasi` packages are standalone modules that
expect a JavaScript N-API runtime, and are out of scope.
