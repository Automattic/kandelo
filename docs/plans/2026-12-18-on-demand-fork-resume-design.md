# On-demand fork resume: design

Status: design for a campaign that starts 2026-12-18. The authoritative
reference stays [`fork-instrumentation.md`](../fork-instrumentation.md); this
note is the record of why and how the replay half is replaced, and is updated
as phases land. Mukundan314's issue #1931 prompted this work. Generating code
at run time had been considered before; their suggestion to apply it to
`fork`, and their proof of concept
(https://github.com/Mukundan314/poc-wasm-fork), led to this campaign and
helped shape its design.

## Purpose

Today every fork-capable function carries two halves: capture (an exception
unwinds the stack and each function saves its frame) and replay (each
function can re-enter itself from a saved frame, through gates in front of
every call site). Replay is about two thirds of the code that instrumentation
adds, and it runs on every call in normal execution: CPython without any fork
is 1.2–5× slower than its capture-only build, and its interpreter loop
compiles to a much larger function. V8 has no Wasm on-stack replacement, so a
long-running loop cannot leave the slow code later.

This design keeps capture and deletes replay from programs. When a stack must
be resumed, Kandelo generates a small Wasm module that continues each saved
frame from its call site, and calls it. Programs run at capture-only speed;
the cost moves to the moment of resume, where it is small and cached.

## Evidence (spike, 2026-12-18)

Measured on Node, Chromium, Firefox and WebKit with a prototype generator
(spike branch `spike/on-demand-resume`; numbers in the campaign log):

- Code: CPython code section 9.23 MB today, 6.26 MB capture-only.
- Runtime, capture-only ÷ today: calls 0.43–0.54, loop 0.25–0.37, objects
  0.29–0.40, startup 0.85–0.91 on all four engines.
- Resume module for CPython's fork stack: 85 KB; bash's 25 distinct frames:
  53 KB. Generation 1–5 ms plus a cacheable 4–20 ms program parse.
- Compile: V8 lazy 0.12–0.34 ms, Firefox 1.3–2.8 ms, WebKit 0.4–0.6 ms;
  link and instantiate under 0.15 ms everywhere. Today's fork round trip is
  35–40 ms.
- Code running in generated continuations: equal to the original for pure
  loops. Calls back into the program cross an instance boundary; on real
  CPython with its interpreter loop in a second instance that cost 0–3% on
  V8 and stayed within ±10% noise on Firefox and WebKit.
- Not covered by the spike: an end-to-end fork that resumes through
  generated code. That is the first gate below.

## Architecture

```
capture (unchanged idea)          resume (new)
--------------------------        -------------------------------------------
fork import returns, state=1      host reads the committed frame chain
transport throws unwind tag       generator: (program, resume map, frames)
each frame's landing saves          -> one module, bodies cached per (fn, site)
  locals and rethrows             host instantiates it, calls its entry
host owns frame storage           continuations restore locals, run peeled
                                    copies of the shipped bodies, and call
                                    the next frame's continuation directly
                                    where the in-flight call was
                                  the innermost calls the leaf: the fork
                                    result (0 / pid / -errno), frame
                                    release, child gate
```

### Capture in the program

Capture keeps today's frame format, frame storage imports
(`__wpk_fork_frame_reserve`/`commit`), unwind tag, module-state and
reference-vector recording. Three changes make it resumable from outside:

1. **One landing per call site** (proposed for phase 4, not built; the
   single function-wide handler and its call selector remain). Frame
   storage that runs out is handled without it: the host keeps room for
   one more frame at the end of the active chunk, and the frame that takes
   that room saves, commits and resumes itself and the frames below it in
   place through `__kandelo_fork_resume_in_place_v1` and a one-slot table,
   then returns its function's results
   ([on-demand resume](../fork-instrumentation.md#on-demand-resume)).
   The proposal wrapped each fork-path call in its own
   `try_table` whose catch lands right after the call:

   ```wasm
   block $after (result R)
     block $caught
       try_table (param A) (result R) (catch $wpk_fork_unwind $caught)
         call $f
       end
       br $after
     end
     ;; landing for call k: still at the call's position
     i32.const k
     call $frame_reserve_k            ;; reserve; 0 means storage failed
     br_if $save                      ;; save locals, commit, rethrow
     call $resume_in_place_R          ;; capture abort or fork sink
   end
   ```

   The call selector local and its store before every call go away. A
   landing that cannot save (storage exhausted) or that is a fork sink
   resumes the frames already saved below it and continues at `$after` with
   the call's results. Today both cases re-enter the function through replay.
2. **No post-instrumentation optimizer.** `wasm-opt` runs before
   instrumentation (recipes that want it already do this) and never after,
   so the instrumenter's record of the shipped bodies stays exact. The
   post-pass bought 3–6% of code size, mostly by simplifying replay code
   that no longer exists.
3. **A resume map.** A custom section `kandelo.wpk_fork.resume_map`
   (format next to `WPK_FORK_RESUME_MAP_SECTION` in `crates/program-abi`)
   lists the functions generated code can call, which the program's
   `__wpk_fork_resume_functions` table holds in that order, and records,
   per activation ordinal: the output function index, the payload size,
   where each
   saved scalar goes (a local, or an offset from the
   scratch base), the scratch spill region, the catch selector and each
   catch arm's payload, each call's reference slots (vector position, local,
   decoder helper) and null locals, and where each call instruction ends in
   the shipped body. (Through version 6 the map also recorded where every
   landing's restore code starts; version 7 leaves that to a rule, see step
   2 under the size measurements.) The restore code is the instrumenter's own: it re-pushes
   the carryovers, arguments and any `if` condition from the dedicated
   locals the activation keeps them in, so the generator copies it instead
   of needing a carryover layout of its own. Offsets are recorded while
   emitting and moved with the code by the shadow-stack guard pass.

The program also exports every global, table, memory and tag by index
(`__wpk_fork_resume_global_<n>` and so on; imported ones are re-exported),
and a funcref table `__wpk_fork_resume_functions` holding, in order, the
functions the resume map lists as callable from generated code: the calls,
tail calls and `ref.func` targets of activation bodies, plus the map's
accessors, vector getters and decoders. A generated import names a slot in
that table, not a function index. (Since 2026-12-29 the program exports a
function that returns its functions by index instead, and the map lists none:
see [`kandelo.fork-functions.v1`](../program-extensions.md#fork-functions-version-1).) The function catalog is not enough:
copied code calls instrumenter helpers (frame selection, codecs, reference
vectors) and imports as well as source functions. To restore the
scalar-global snapshot with the state left at normal, the host calls the
existing `wpk_fork_rewind_begin(buf)` and then `wpk_fork_rewind_end()`; the
flip replaces the pair with one control. Function bodies that use passive
segment instructions (`memory.init`, `data.drop`, `table.init`, `elem.drop`)
cannot be copied into another module; the generator refuses them.

Replay-only output disappears: preamble restore, gates, landing dispatch,
argument re-materialization, split loops, transports' rewind branches,
resume thunks, the resume catalog, the resume table and its peek imports,
`frame_next`/`frame_peek`, the rewind and abort controls, and
`wpk_fork_resume_start`/`thread`/`sink`.

### The generator

`crates/fork-resume` is a `no_std` + `alloc` Rust library. Input: a source
it can read program bytes from, the program's resume map and fork
capabilities, and the frames to resume as `(activation, ordinal, call
index)` from outermost to innermost. Output: a module of continuations plus
an import manifest.

The generator does not hold the program. It indexes it once with
`wasmparser`, reading a 1 MiB window at a time up to the start of the Code
section, and keeps the index spaces and the type section. It then walks
the Code section's body sizes to find each activation's body, reading a
window only where the next size is not already held. It checks every
resume map entry but keeps the map encoded, with where each entry starts.
To generate, it reads only the bodies of the functions on the stack,
checking each body's size prefix again so a program that changed after
indexing fails, and decodes only their entries. A map written for other
code fails when its offsets do not land on the copied body's
instructions. The resume map and capabilities are custom sections
after the name section, so the caller passes their contents rather than
the generator reading to the end of the program. Indexing parses the
sections before the code and walks the Code section's size prefixes, so it
reads the windows that hold them: 1.4 MB for bash (2 reads) and 7.0 MB for
an 11 MB CPython build (7 reads). Measured as Wasm in Node, indexing takes
1.3 ms for bash and 4.8 ms for that CPython build, down from 5 to 6 ms
when the map carried body offsets and indexing checked every entry's
absolute offsets.

For frame `(F, k)` it emits one function `() -> R_F` that declares only the
locals it uses:

- restore the saved locals the rest of `F` reads from the payload of the
  frame node at the `cursor` global (scalar loads,
  scratch region `memory.copy`, reference decodes through the program's
  existing reference imports), then advance the cursor. The payload pointer
  is re-read rather than kept in a local, which would enlarge every resumed
  frame;
- run a peeled copy of `F`'s shipped body that enters each construct on the
  path to call `k` (block, if arm, loop, try_table, keeping catch clauses
  and results), re-pushes the carryovers from their locals, and in place of
  the call calls the next frame's continuation directly. Argument code and
  `if` conditions whose values are dropped are skipped when they are pure;
- continue with the rest of `F`'s body unchanged, so loops run at full
  speed and the copied capture code can save the frame again with `F`'s
  original identity.

Loops on the path become `block X { block R { tail of the iteration; br X }
loop copy }`. Each loop on the path that the remainder can restart gets one
full copy, so a continuation is at most the function's size times the loop
depth; the spike's shared copy (one copy of the outermost restarted loop,
deeper heads reached through a selector) is a later size optimization.
Frames of large functions are modules of their own, which other stacks of the
program share (`fork_resume::split`).
Remainders that cannot be reached are pruned. Every other call goes to the
program's own functions through imports resolved from
`__wpk_fork_resume_functions`.

Restoring a frame mirrors what replay's preamble did: scalar fields into
their locals, the scratch spill region back to the restored scratch base,
the catch selector and the latest catch arm's payload, then the reference
slots that the saved call's landing needs, read from the frame's reference
vector and decoded through the program's own helpers. Because the call is
known when the code is generated, the per-call guards replay needed are
gone.

A continuation's body depends only on `(F, k)`; only its call to the next
frame depends on the stack. The generator can therefore cache peeled bodies
per program and site and assemble a module per stack, and the host can
cache compiled modules by the stack's site sequence, which repeats when a
program forks from the same place. Recursion shares one function, which
calls itself; a site whose next frame differs by depth picks it with a
comparison on the depth, or a `br_table` when there are many.

### Linking and the leaf

The generated code reads the committed frame chain in place: the host
instantiates the generated module with a mutable cursor global set to the
outermost frame's node (`resume.cursor`), a mutable depth global set to 0
(`resume.depth`) and the leaf (`resume.leaf`), then calls the entry export
`resume`. Each continuation reads its payload after its node's header,
then moves the cursor to the node's previous (next inward) node and adds
one to the depth. (The first version wrote the payload pointers to a frame
array in program memory; mapping it needed memory after the fork had
already happened, and a failed capture could not map it at all.) Because each continuation calls the next directly, the resumed
stack is a real chain of engine frames: exceptions, a later fork's unwind
and stack traces pass through it as through the original frames, and each
frame is no larger than its function needs.

The leaf calls one typed host import. For fork it releases the frame chain,
and returns the result: the pid in the parent, `-errno` on failure, and 0 in
the child after it has posted its readiness and passed the commit gate
(today's `fork_replay_ready` / commit protocol, moved from the replayed
`kernel_fork` call to the leaf).

### Per consumer

| Case | Today | On demand |
|---|---|---|
| Child start | replay from `wpk_fork_resume_start` into `kernel_fork` | instantiate, restore module state and globals, generate, call the entry; leaf returns 0 |
| Parent after fork | unwinds fully and replays | same path; leaf returns the pid |
| `fork()` fails | abort replay (state 3) | same path; leaf returns `-errno` |
| Frame storage fails mid-unwind | the live frame restarts its loop and replays committed frames | the frame that takes the room kept for it saves itself, resumes itself and the frames below it in place and returns; leaf returns `-ENOMEM` |
| Fork sink | the sink commits its frame, calls the boundary, replays itself | the sink commits its frame and calls the in-place import, which forks; it resumes itself and the frames below in place and returns. A sink-rooted child starts at the sink's continuation |
| Fork inside a catch | frame records the catch arm; replay rethrows into the handler | the call site is ordinary code inside the handler; the `exnref` local is restored like any reference. Legacy `try`/`catch` on the fork path is translated to `try_table` first |
| Fork from a pthread | child entered through `wpk_fork_resume_thread` | the thread start function is frame 0; the host treats its return as today |
| Borrowed vfork | child replays the parent's nodes without consuming them | continuations only read payloads, so the child resumes from the parent's frames and the parent resumes later from the same frames |
| dlopened side module | each module is an activation; the journal orders frames; resume tables are mirrored in every module | each module ships its own resume map; one generated module spans modules, importing each instance's functions and the exact globals, GOT entries, memory and table that instance was given. The child still recreates side modules at their original bases first. Cached continuations are keyed by module and dropped at `dlclose` |
| Local continuations (Ruby and D fibers) | in-body replay inside the instance, no host | one generated function per saved call site, not per stack, in a table the program owns. The provider writes each frame's slot into its node and the functions call each other through the table, so only a new site calls the host and no JavaScript frame sits on the fiber's stack |

### Side modules

A program that loads libraries with `dlopen` runs several instances that
share memory and the indirect function table. Each module is instrumented on
its own and ships its own resume map, function table export and entity
exports, so each module instance gets its own generator input, keyed by its
bytes.

A saved stack can mix frames from several instances: the main program calls
into a library that calls back into the program before `fork` is reached.
The frame storage imports each instance is given are distinct, so the host
records which instance committed each frame, as the journal does today. The
host then generates one module for the stack that imports each instance's
functions, globals (its GOT entries and `__memory_base` / `__table_base`
included), memory and tables under per-instance names. All continuations
live in that module, so a frame in a library calls the next frame in the
main program directly, and the reverse.

The child still recreates each side module at its original memory and table
bases before resuming, as today, because the frames hold absolute addresses
and table indices. A library instrumented for complete side-module boundary
coverage (`env.fork`) treats every function import and unresolved indirect
call as a possible fork boundary; a continuation's in-flight call can be any
call, so those boundaries need nothing special. A program that
imports the historical `__wasm_dlopen` runs library initializers from a
staged loader driver the instrumenter generates; a fork in an initializer
has that driver on its stack, and the driver has a resume map entry like the
program's own functions. `dlclose` drops the cached
continuations of the closed module. A library that cannot fork is refused
under the `traced-entries` contract, as today.

As built: the generated module numbers a stack's programs by first
appearance and imports program `k` from module `program.<k>`, with one
cursor per program (`resume.cursor.<k>`) and one shared depth. The
generator interface is version 2: `fr_load` adds a program, `fr_read`
names the program it reads, and each site carries its program. A Worker
names its main program `main` in stack shapes, the same in every Worker,
and a side module by its activation id, which other Workers may number
differently; so modules for stacks that cross a side module stay in their
Worker and are not reported to the kernel worker. Content-hash keys would
let them be shared; that is a follow-up. The generator's memory maximum
is sized from the resume maps of all the programs it holds, and the host
replaces it with a larger one when a new program does not fit. A stack
mixing replay and on-demand activations fails at resume.

### Grouped variants

A package's grouped (shared-memory) variant is translated from its
instrumented executable after instrumentation: every body is rewritten so
memory accesses go through the group's address translation, and defined
function indices shift past the translator's growth import. Generated
resume code is not part of the program, so translation cannot rewrite it.
It therefore addresses memory only through three accessors the
instrumenter adds to the program (load i32, load i64, copy), which the
resume map names; in a grouped variant they are translated like any other
function. The translator carries the resume map through, moving its body
ranges, offsets and function indices, refills the functions table with
every output function and exports the globals it adds. The generator and
host need no knowledge of groups. Found by the phase 3 gate, when the
first on-demand bash's grouped variant could not fork (2026-12-19).

### Memory64

A memory64 program takes the same interface with 64-bit pointers: the
extension's reserve and commit take and return the process memory's
pointer type, the accessors take i64 addresses, frame nodes hold 64-bit
links (payload at node offset 32, `WPK_FORK_RESUME_NODE_PAYLOAD_OFFSET_64`),
and the generated cursors are i64 globals. Version 1 of the extension was
changed in place rather than given a v2, because it has not shipped. Added
for mariadb's wasm64 outputs, which are fork-instrumented (2026-12-19).

### Host surface

On the JavaScript hosts the generator is a Wasm module built from the same
crate, run once per kernel in its own Worker (step 4 under
[Size and memory](#size-and-memory)). It reads each program's bytes
through its `fr_read` import and takes the capabilities, resume header
and resume map from the compiled module's custom sections. The header (`kandelo.wpk_fork.resume_header`,
12 bytes) holds the largest payload, which every forking process needs
for the room it keeps; reading it copies no map. With one shared copy of each program image per kernel (#2109),
the bytes the generator reads are that copy. The process worker asks the
generator for a module, compiles the result, instantiates it
with imports taken from the program instance (function catalog, exported
globals, tags, memory, tables, the frame and reference imports it was given)
and fills `T`. Wasmtime links the crate natively. This replaces the
TypeScript rewind driver, the replay event journal, the resume catalog and
the resume-table mirroring. Policy (what to resume, the leaf result) moves
into Rust with the generator; the host keeps engine work: compile,
instantiate, table writes, the worker gate.

A forked child starts with the parent's cache: `WebAssembly.Module` objects
can be sent to the child worker with the fork launch.

Phase 3 status: the kernel embeds the generator module
(`crates/kernel/build/fork_resume.rs`, host adapter 62), and the host
compiles it at kernel init for the kernel's generator Worker. While replay
remains, the frames still come from the TypeScript coordinator's linked chain and
journal (`takeOnDemandFrames`), and the leaf is the existing replay branch
of `kernel_fork`, so the child's commit gate is unchanged. Each Worker
keeps compiled modules by stack shape, the 16 most recently used
(`ForkResumeCode`), and asks the generator only on a miss. It reports
each module it compiles to the kernel worker, which keeps them per
program (keyed by the compiled program module fork children inherit) and
seeds every launch of that program with them. The report races the fork
it precedes, so the first child from a new shape still misses; it then
finds the module's bytes in the generator, which the parent asked for at
capture. Peeled bodies are not yet cached inside the generator.

### Code lifetime

A cached continuation module is kept while any stack might call it and
dropped under a per-program bound (WebKit charges compiled code against the
page budget). Dropping our reference is always safe: an engine keeps an
instance alive while its code is on a stack. A forking server's main loop
lives in generated code after its first fork; its next fork unwinds those
frames too, so nothing generated is pinned beyond the current stack.

## Size and memory

Measured 2026-12-19 from the same linked input, replay with its
post-instrumentation `wasm-opt -Os` against on-demand (`zstd -19` for
compressed sizes):

| | Replay | On demand |
|---|---|---|
| bash code section | 1,753,745 | 1,399,546 (-20%) |
| bash file, compressed | 628,231 | 675,973 (+7.6%) |
| CPython code section | 9,230,802 | 7,084,460 (-23%) |
| CPython file, compressed | 3,095,070 | 3,158,948 (+2.1%) |

On-demand halves the code instrumentation adds (bash 697 KB to 343 KB,
CPython 4.48 MB to 2.33 MB). The resume map (78 KB and 386 KB compressed)
compresses about half as well as code and cancels the saving; on-demand
output also cannot run the post-optimizer, keeps the name section, and
carries a table of every function (steps 1 and 2 below changed the
resume map and that table). Compiling is cheaper: an eager
optimizing compile takes 28% (bash) and 13% (CPython) less time on V8 and
up to about 70 MiB less memory. Compiled code and program bytes are shared
per program, not per process, so those savings do not multiply with forks.
What does: each instance's tables, and the generator each resumed process
loads.

Run time, measured 2026-12-19 with `xtask perf-program` on the partial
`shell` image (a resident copy for the browsers, whose benchmark page
sets no lazy-file base), 10 rounds on Node and 6 per browser, medians,
on-demand time over shipped replay time:

| Workload | Node | Chromium | Firefox | WebKit |
|---|---|---|---|---|
| CPython loop | 0.61 | 0.30 | 0.27 | 0.34 |
| CPython recursive fib | 0.85 | 0.54 | 0.57 | 0.65 |
| CPython objects | 0.74 | 0.47 | 0.64 | 0.59 |
| CPython loop after one fork | 0.45 | 0.34 | 0.42 | 0.43 |
| CPython startup | 0.90 | 0.88 | 0.90 | 0.95 |
| bash arithmetic loop | 0.82 | 0.75 | 0.84 | 0.87 |
| bash function calls | 0.91 | 0.87 | 1.16 | — |
| CPython one fork | 1.05 | 1.21 | 1.21 | 1.23 |
| CPython eight forks | 1.17 | 1.21 | 0.82 | 1.17 |
| bash one subshell | 1.02 | 1.21 | 1.15 | 1.25 |
| bash 16 subshells | 1.10 | 1.06 | 1.01 | 1.07 |

Code runs much faster on demand, after a fork as before one. Firefox's
bash function-call run takes 8 to 9 s in every variant, and WebKit's
shipped replay bash crashed on it, so neither ratio says much.

Forks cost more only when a stack shape is new. Profiled 2026-12-20 from
the step-2 builds with timestamps at each fork stage (bash 16 subshells,
CPython 8 forks, Node, Chromium and Firefox, medians of 3 rounds): from a
shape's second fork on, a fork takes as long as replay's or less (bash
14.1 ms against 15.3 on Chromium, CPython 14.8 against 16.5). The table
above was measured before step 1, when each launch also copied the resume
map, and CPython's loop has two shapes (its eval loop forks from a
different call site after the first pass), so its second fork misses too. On a miss
the shape is generated twice, each time by a generator the Worker loads
first:

| First fork, Chromium | Replay | On demand | Child generator load, generate | Parent generator load, generate |
|---|---|---|---|---|
| bash | 20 ms | 40 ms | 5, 7.5 ms | 2, 2 ms |
| CPython | 23 ms | 88 ms | 11, 23 ms | 6, 12 ms |

The child resumes first, while the parent waits in the fork, and misses;
then the parent resumes and generates the same shape again. Compiling the
generated module takes about 1 ms, instantiating it 0.05 ms. Generation
is slower in a cold Worker; natively the crate generates bash's stack in
0.9 ms and CPython's in 8.1 ms. CPython's cost is one frame: the
continuation of its eval loop function is a 520 KB copy of most of that
function and takes 7 of the 8 ms; every other frame takes 0.2 ms. Node
shows the same pattern (CPython +57 ms on its first fork, +32 ms on its
second), and on WebKit the 16 subshells take 21 ms longer, as the first
fork alone would explain. The shared generator (step 4) removes the
second generation and the per-Worker loads, and can start generating
before the child needs the module.

The aim is that a running program holds no bytes it does not use. The
work, in order:

1. Done. A 12-byte `kandelo.wpk_fork.resume_header` holds the largest
   frame payload, which left the map's header, so a forking process no
   longer copies the whole map to read four bytes, and the generator's
   sizing no longer copies every map again for its length. On-demand
   output declares no replay resume thunks and no resume catalog, and its
   activations take no host resume-table slots; the function catalog
   stays, because function-reference recipes use it. Without the name and
   build-key sections, bash went from 1,943,152 to 1,899,703 bytes (656,509
   to 643,000 compressed, -2.1%) and CPython from 11,373,629 to 11,154,322
   (3,158,948 to 3,108,820, -1.6%); code shrank by 18 KB and 100 KB, and
   each instance drops a 1,933- and a 7,903-slot table.
2. Done. Map version 6 stores call and region offsets relative to the
   previous one and no function-body offsets, which the generator reads
   from the Code section's size prefixes. It lists the functions generated
   code can call, and `__wpk_fork_resume_functions` holds exactly those:
   2,199 of bash's 4,362 functions and 4,783 of CPython's 13,461, down
   from 6,295 and 21,364 slots per instance. The compressed map went from
   77,918 to 51,734 bytes for bash (-34%) and from 385,803 to 237,170 for
   CPython (-39%). Without the name and build-key sections, bash went from
   1,899,703 to 1,871,824 bytes (643,000 to 613,972 compressed, -4.5%)
   and CPython from 11,154,322 to 10,993,797 (3,108,820 to 2,958,089,
   -4.8%). Both are now smaller compressed than the replay builds in the
   table above (628,231 and 3,095,070), by 2.3% and 4.4%.
   Map version 7 leaves out what the generator can find: it walks each body
   anyway to know the operand stack's height, and the instrumenter's restore
   code always starts at the last instruction before the call that finds none
   of the enclosing construct's operands on the stack. The map keeps one
   number per call, where it ends, and writes saved locals as runs. The
   compressed map went from 49,990 to 20,107 bytes for bash, 229,109 to
   89,853 for CPython and 439,748 to 170,860 for Ruby, and the whole
   compressed programs shrank by 4.9% (CPython) and 5.4% (Ruby). The generated code is the
   same byte for byte at all 13,457, 72,614 and 142,635 call sites. Finding
   the calls by rule as well would save bash about 14 KB more, but it would
   have to recognize the instrumenter's callees, so the map still says where
   each one ends. The instrumenter refuses its own output where the rule does
   not hold, because a frame restored from the wrong place would run with
   wrong operands.
3. The map leaves installed programs. Every build embeds it, so a program
   runs from a build directory, as a copy or as another user, with no
   option to choose. The package installer splits it out as its last step,
   after instrumentation and grouped translation, as packaging tools move
   debug information to `/usr/lib/debug`. The program's resume header
   gains the map's absolute path, full SHA-256 and length, and the program
   carries either the map or those fields, never both; the header itself
   stays, so an embedded map's largest payload is read the same way. The map goes to
   `/usr/lib/kandelo/fork-resume/<package>/<program>.<sha256-16>.map`:
   the owning package and the output name for people, and the first 16 hex
   digits of the map's own hash, so `sha256sum` matches the name. It ships
   in the same lazy archive as its program, so running the program never
   needs another request. The kernel opens exactly the recorded path,
   verifies it, and refuses the program at exec when the map is missing or
   does not match. A user's own installed program keeps its map embedded.
   The name section moves the same way, to the detached-debug location, so
   stack traces keep names.
4. Done. One generator per kernel in its own Worker, not one per resumed
   process; a forking parent asks it for its module when it seals its
   capture. Built as described below.

### Shared generator

Before step 4 every process Worker that missed its module cache loaded its
own generator: a private memory declared at 64 MiB plus four bytes per map
byte, which the Worker kept for its life, and an index of each program it
had generated for. A kernel running a shell and its children could hold
one per process. Now there is one per kernel (`host/src/fork-resume-service.ts`,
`fork-resume-service-worker.ts`, `fork-resume-generator.ts`).

- **Where.** A dedicated generator Worker, which the kernel worker starts
  when a Worker first connects, so a kernel whose programs never fork pays
  nothing. Not the kernel worker itself: generation is synchronous, so
  every process's syscalls would wait behind it (up to 24 ms for CPython's
  stack, measured above). The native host calls the crate directly and
  needs no Worker.
- **Programs by content.** The generator holds programs keyed by content,
  and the same keys name programs in stack shapes: a main program by its
  fork template ID (the kernel's content identity for the image, which the
  launch already carries), a side module by the SHA-256 of its bytes,
  which its activation already computes. A side module's shape is then the
  same in every process, so modules for stacks that cross a library are
  shared like any other. A thread Worker names the original program, so
  the thread variant's moved offsets (D15) stop mattering. Two instances
  of the same bytes on one stack stay two programs of it: generator
  interface 4 takes the stack's programs as a list (`fr_stack`), which may
  name one loaded program twice.
- **Connecting.** At its first need a process or thread Worker makes a
  `MessageChannel` and a 128 KiB shared response buffer, and posts one end
  and the buffer to the kernel worker (`fork_resume_connect`), which starts
  the generator Worker if none runs and passes both on. That is the only
  message through the kernel worker; everything else goes over the
  channel.
- **The request.** A Worker that misses its cache posts its stack (the
  programs' keys and the sites) on the channel and waits on the response
  buffer with `Atomics.wait`, as for a syscall. The generator serves its
  messages in order and answers in the buffer: the module bytes when they
  fit the window, the length of a longer module, which the Worker fetches
  into a buffer of exactly that size, an error, or the key of a program it
  does not hold. The Worker then posts that program (its compiled module,
  for the custom sections, and its bytes; a main program's bytes are the
  kernel's shared image, so this copies nothing) and asks again. So
  side-module bytes reach the generator only when a stack first crosses
  the library, and no buffer declares a growable maximum (JavaScriptCore
  charges declared maxima).
- **Generate at capture.** The parent posts its stack, with any program it
  has not yet sent on its channel, when it seals the capture, before the
  fork syscall, and does not wait. The child's Worker takes 8 to 17 ms to
  start and reach its resume in Chromium (more on Node), time generation
  can use; the parent's own resume and the child's then find the bytes.
- **Caches.** The generator keeps the 32 most recently generated modules,
  up to 32 MiB, by shape, and a failure generating one, so a fork child
  that misses gets its parent's module without generating again. Process
  Workers still compile what they receive and report it
  (`fork_resume_module`) for the kernel worker to seed later launches;
  compiling in the generator Worker instead would delay the requests
  queued behind it, and a module cannot reach a Worker that is waiting.
- **Memory.** One generator memory per kernel, its maximum sized from the
  maps of the programs it has indexed (`forkResumeGeneratorMaxPages`),
  capped at the module's 512 MiB, and at most 16 programs held. Past
  either limit it drops the least recently used programs the current
  stack does not cross, freeing their indexes; when the next program needs a larger maximum it
  starts a new instance and indexes the rest again. A dropped program is
  asked for again when a stack reaches it. `runtime-memory-profile.ts`
  budgets one generator per kernel.
- **Failure.** A generator trap or a refused program comes back as an
  error naming the program and what failed, and the waiting Worker fails
  its resume loudly. A trap also ends that instance: the next resume starts
  a new one. If the generator Worker errors or exits, the kernel
  worker counts a failure in a status buffer every launch gets
  (`forkResumeStatus`); a waiting Worker checks it every second, fails its
  resume, and its next request connects to a new generator Worker. A host
  with no generator Worker refuses each connection in its buffer.
- **Contract.** Policy stays in the Rust generator; the TypeScript in
  both hosts only carries requests and bytes. The request and response
  layout is a contract between two host Workers, both in the same host
  build, so it lives in `fork-resume-service.ts` rather than
  `crates/shared`, and the kernel's exports did not change (host adapter
  62).

The generator runs in its own Worker, not in the kernel worker: generating
a resume must never block another process's syscalls (decided
2026-12-19).

Measured after step 4 (2026-12-20, `xtask perf-program` on the resident
shell image, bash and CPython from the step-2 builds against the shipped
replay builds, one fresh kernel per sample; Node 10 rounds, browsers 6;
medians, no failed sample):

| Extra cost over replay | Node | Chromium | Firefox | WebKit |
|---|---|---|---|---|
| bash, first fork | +27 ms | +10 ms | 0 ms | +14 ms |
| bash, each later fork | +0.4 ms | +0.4 ms | -1.5 ms | +0.3 ms |
| CPython, first fork | +24 ms | +39 ms | +103 ms | +26 ms |
| CPython, each later fork | +0.4 ms | -0.6 ms | -7.8 ms | +2.0 ms |

The first fork is the `fork1` workload less `start`, and a later fork is
`fork16` (bash) or `fork8` (CPython) less `fork1`, over the extra forks.
Firefox's CPython figures are noisy: its replay first fork came out at
-29 ms. Before step 4, the stage profile above (Chromium, and its Node
run) put CPython's first fork 65 ms (Chromium) and 57 ms (Node) over
replay; it is now 39 and 24 ms over. Bash's first fork was 20 ms and 22 ms over and is now 10 and 27 ms
over, so for bash step 4 did not shorten the first fork on Node. Those
earlier figures came from timing each stage, not from the whole run, so
compare them only roughly. Later forks now cost what replay costs on
every host. What a first fork still pays is mostly starting the generator
Worker and indexing the program, because every sample boots a fresh
kernel. Starting the Worker when an on-demand program launches, instead
of at its first fork, would take that off the fork, at the cost of
memory in kernels whose programs never fork. That is a decision for the
maintainer, not yet made.

## ABI

On-demand resume ships first as a program extension, beside replay
(maintainer decision, 2026-12-19). An on-demand program imports its frame
storage from `kandelo.fork-resume.v1` and none of the replay frame imports
([program extensions](../program-extensions.md#fork-resume-version-1)).
The capability bit stays outside `WPK_FORK_CAP_KNOWN_MASK`, whose value is
part of the program digest: adding it would invalidate every built program.
Package installation and the hosts accept the bit only beside the
declaration, and a host without the extension refuses the program before
instantiation. Replay artifacts are unchanged. The extension's version
covers the resume map format and the exports the generated code imports,
because packages are built before the kernel that resumes them; an
incompatible change to either after the extension lands needs a new module
version. The snapshot records the kernel exports that carry the generator,
and the kernel build checks the generator's interface (its exports, memory
limits and `WPK_FORK_RESUME_MODULE_VERSION`).

The hard switch to on-demand only is the last phase and is decided
separately. It is program-visible: removed exports and imports (replay
controls, resume catalog and table), a single resume control, and the
landing protocol. It needs an `ABI_VERSION` bump, a regenerated
`abi/snapshot.json`, and a rebuild of every fork-using package and of the
SDK. Old artifacts fail admission loudly, as today.

## Phases and gates

During the campaign both kinds of artifact exist on the branch: the
instrumenter gets an on-demand mode, and the host picks the resume path from
the artifact's capability section. The last phase deletes replay and the
mode switch.

1. **Instrumenter on-demand mode.** No replay output, the resume map, the
   entity and function-table exports (`--resume on-demand`, with
   `--post-optimize none`). Per-call landings move to phase 4.
   Status: built. bash and CPython instrument and validate; their code
   sections are 1,418,078 and 7,071,240 bytes (today's full output: 1,753,745
   and 9,230,802). Their resume maps, in LEB128 with code offsets stored as
   deltas within each call and region, are 156,676 and 850,007 bytes
   (69,327 and 344,708 after zstd -19, beside 384,941 and 1,701,425 bytes of
   compressed code). The first, fixed-width format was 3.2 times larger.
2. **Generator crate.** Port and harden the spike's peeling. Gate: Rust
   differential tests under Wasmtime: for each fixture, run to the fork,
   capture, generate, resume, and compare the result and memory with an
   uninstrumented run; fork again from inside generated code.
   Status: built (`crates/fork-resume`, `no_std`, also builds for
   `wasm32-unknown-unknown`). The differential tests cover loops, `if`
   arms, shadow-stack frames, carryovers, a mutable global, forks inside a
   `try_table` body and after its catch lands, and a typed function
   reference live across the fork. A second fork from generated code saves
   byte-identical frames. Every one of bash's 13,478 and CPython's 69,977
   (activation, call) sites generates a module that validates; the mean is
   0.20 and 0.69 ms per site including validation, the worst 1.5 and
   6.7 ms (CPython's interpreter loop, 528 KB). Exception references in
   frames (bash's setjmp/longjmp) generate and validate but run only through
   the host's exception codec, so phase 3 is their first execution test.
3. **Host resume for main-program fork.** Child, parent and failed fork on
   Node and browsers. Gate: host fork tests, bash `( : )` and command
   substitution loops, CPython `os.fork()` and `subprocess`, on Node,
   Chromium, Firefox and WebKit.
4. **Remaining consumers.** References and exceptions in frames, legacy EH
   translation, storage failure, sinks, pthreads, vfork, side modules, local
   continuations (Ruby, D). Gate: the matching existing host tests, moved to
   on-demand artifacts.
5. **Flip.** Build every fork-using package in on-demand mode, delete replay
   emission and the TypeScript rewind driver, bump the ABI, update
   `fork-instrumentation.md`. Gate: full host test suite, POSIX and libc
   conformance suites, browser tests, and all benchmark suites on Node and
   browsers against `develop`.
   Status 2026-12-22: on demand is the default for every fork-using program,
   including those the SDK links inside Kandelo and guest-local
   continuations. Replay stays as `--resume replay` instead of being deleted:
   it takes the legacy exception handling on-demand mode refuses, and lets
   the two be compared. Keeping it needs no ABI bump, and existing replay
   programs run unchanged.

## Risks and open questions

- The resume map is the largest on-demand overhead after code; see
  [Size and memory](#size-and-memory) for its composition and the plan.
- A generated module repeated the program's whole type section, most of a
  typical module's bytes and compile time. Since 2026-12-25 it declares only
  the types its continuations use.
- Per-call `try_table` landings are new; their steady-state cost must be
  measured against today's single function-wide handler (expected zero-cost
  on all engines, not yet measured).
- Fiber switch cost for Ruby and D moves from in-instance replay to a host
  import plus an instantiation; measure on a fiber benchmark before phase 5.
- Dropping the post-instrumentation `wasm-opt` pass changes package sizes.
  Measured 2026-12-19, the compressed net is larger, not smaller
  ([Size and memory](#size-and-memory)).
- Generator memory: the generator reads the program through the host and
  keeps only an index of it, so its memory no longer grows with the
  program. What does grow is generation's working set, with the largest
  function body on the stack: measured as Wasm at 100 to 190 bytes per
  body byte, so peaks of 8.8 MB for bash and 31.5 MB for an 11 MB CPython
  build over every site. The host declares a maximum of 64 MiB plus four
  bytes per resume map byte, which covers bodies up to about 300 KB (the
  largest in rustc); a larger body makes the generator trap, and the host
  reports the trap with its memory use. WebKit charges a declared
  maximum at construction, so `host/src/runtime-memory-profile.ts`
  budgets it (`forkResumeGeneratorMaxPages`, one per live process that
  has resumed). The 64 MiB base is provisional, for both profiles. One
  generator per kernel replaces the per-process generators
  ([Size and memory](#size-and-memory), step 4).
- Engine stack depth. A resumed stack runs as generated continuations, not
  the program's own frames, so the depth an engine can resume changes.
  Measured 2026-12-18 in the browser host with a recursive function that
  forks at depth N: the deepest N at which parent and child both finish,
  found by bisection in one page, and in parentheses the same recursion
  without fork:

  | Engine | Replay | On demand |
  |---|---|---|
  | Chromium | 8,289 (11,731) | 5,739 (6,313) |
  | Chromium, Liftoff only | 5,739 (6,313) | 5,739 (6,249) |
  | Chromium, TurboFan only | 4,783 (5,229) | 5,739 (6,313) |
  | Firefox | 7,014 (8,034) | 7,906 (8,034) |
  | WebKit | 443 (1,577) | 1,073 (1,766) |

  The continuations are kept as small as the program's own frames: they
  take no parameters, declare only the locals they use, re-read the payload
  pointer instead of holding it in a local, call the next frame directly,
  and reach program functions through local thunks, because V8's Liftoff
  reserves spill slots in a function that calls an import. With these, V8
  spends no more stack per resumed frame than per replayed frame (less
  under TurboFan), and Firefox the same.

  On Chromium the on-demand limit is the parent's original descent: the
  fork import's JavaScript overflows on top of the program's own frames.
  With a fresh browser for every attempt both modes stop at 5,739, so a
  first run is at par. Replay's 8,289 is warm: V8 shares compiled code
  between the workers of a page, and the replayed function, which returns
  normally, was tiered up and inlined into itself in earlier attempts. An
  on-demand activation that forks never returns in the program's code (the
  parent unwinds it and the rest runs in generated code), and V8 counts
  tier-up at returns and loop back-edges, so the forking function stays in
  Liftoff; each fork's generated module is also new code. Caching
  generated modules per stack shape would let continuations tier up across
  forks. On WebKit the resume is still the limit, at about twice the stack
  per frame of the program's own recursion; it is not yet explained. Every
  limit is the documented
  [engine stack depth](../browser-support.md#engine-stack-depth) boundary,
  which P-10 (4,096 frames) crosses on WebKit in both modes.
