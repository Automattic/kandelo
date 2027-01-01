# JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN

Status: confirmed on Playwright WebKit builds webkit-2359 (reported as
26.6) and webkit-2388 on macOS. `repro.html` does not crash Safari 27.3.1.
Its script crashes Bun 1.4.4, where Kandelo has no workaround, and not Bun
1.5.0, which has WebKit's fix. Another project reported the same crash as
https://bugs.webkit.org/show_bug.cgi?id=330591, and it is fixed.

## Defect

When one thread grows a shared `WebAssembly.Memory` by at least one page
while another thread destroys a `WebAssembly.Instance` that imports the
same memory, the web content process crashes: `EXC_BAD_ACCESS` (SIGSEGV)
at address `0x10`. The faulting thread is in

```
JSC::JSWebAssemblyInstance::updateMatchingCachedMemoriesConcurrently(SharedArrayBufferContents const&) +72
JSC::SharedArrayBufferContents::tryGrow(...) +812
JSC::Wasm::Memory::growShared(VM&, PageCount) +688
```

entered from JavaScript `WebAssembly.Memory.prototype.grow`
(`webAssemblyMemoryProtoFuncGrow`) or from the Wasm `memory.grow`
instruction (`operationGrowMemory`). At the same moment another Worker
thread is inside `JSC::JSWebAssemblyInstance::~JSWebAssemblyInstance()`,
reached either through VM teardown (`~VM` → `Heap::lastChanceToFinalize`,
after `terminate()` or the worker's own `close()`) or through an ordinary
garbage-collection sweep in a live worker. A grow visits every instance
importing the memory to update its cached base and size, and it reaches
one that is being destroyed.

Neither the WebAssembly JS API nor the threads proposal allows a script to
crash the engine: growing a shared memory must succeed or throw
`RangeError`, whatever other agents do with their instances.

## Cause, from WebKit source

Read at WebKit main 8f6bbf45d168 (around webkit-2359) and 8ee68a3a15d3 (the
fix's parent). A grow (`SharedArrayBufferContents::tryGrow`) walks the
memory handle's `InstanceAnchor`s and, under each anchor's lock, calls
`JSWebAssemblyInstance::updateMatchingCachedMemoriesConcurrently`, which
reads every `m_memories[i]` (the instance's `JSWebAssemblyMemory`, the same
cell as the Worker's `WebAssembly.Memory` object) and then its
`memory().shared()`. An instance unregisters its anchor only as the first
statement of its destructor. The memory object is a separate cell, often a
lower-tier precise allocation like the instance itself: VM teardown
(`MarkedSpace::lastChanceToFinalize`) and ordinary sweeps can destroy it
first, its `Ref<Wasm::Memory>` becomes null, and the grow reads
`m_shared` at offset 0x10 of null, the recorded fault address. In the
installed webkit-2388 the faulting instruction is that load.

Fixed upstream by 2bde8cfd8ecd (327337@main, 2026-11-19,
https://bugs.webkit.org/show_bug.cgi?id=330591, "Refresh shared-memory
caches without the JS memory wrapper"): instances keep their own
references to the underlying memories. The Safari release branches
`safari-7624.5.3.10-branch` and `safari-7625.2.8.18-branch` have neither the
fix nor a cherry-pick of it. `safari-7626.1.17.18-branch`, the line Safari
27.3 is built from, does not have it either, but an earlier change there
("Update cached memory base+size from Wasm::Memory", 2026-10-24) already
makes an instance hold its own references, and Safari 27.3.1 survives
`repro.html` (below). The same fix closes a second window, in which a new
instance keeps an old memory size. Safari 27.3.1 still has that one; it is
recorded as
[`JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE`](../JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE/entry.md).

The reporter of bug 330591 runs an x86-64 emulator that hit this crash. It
works around it in WebKit as Kandelo does for memory groups: it grows the
memory to its maximum before any guest runs.

## Why Kandelo is affected

Each guest pthread runs in its own nested Worker that binds one instance
to the process memory. When the thread exits, the worker posts
`memory_quiescent` and closes itself, and the kernel worker terminates it.
Meanwhile the rest of the process keeps growing that memory: the kernel
worker grows it for thread slots and brk/mmap, and guest code grows it from
Wasm. On WebKit the tab then crashes. `select-signal-browser.spec.ts`,
whose guest creates and exits threads quickly, failed this way on WebKit
with "Target page, context or browser has been closed"; three crash reports
from those runs (2026-10-26) carry the signature above. Any threaded
program in Safari can hit it.

## Workaround and its cost

On JavaScriptCore (detected from the user agent with
`isJavaScriptCoreUserAgent` in `host/src/shared/runtime-memory-profile.ts`, the
same check that selects JSC's process-memory budget):

- Browser process and thread workers keep every instance bound to a shared
  memory reachable until their program ends (`host/src/program/wasm-instance-retention.ts`),
  so the garbage collector never destroys one while another thread can
  still grow it. Every such instance is recorded: the program's own and its
  side modules' (`host/src/program/main.ts`, `host/src/program/dylink.ts`), the
  generated modules that resume a fork or a continuation
  (`host/src/program/fork-on-demand-resume.ts`), the syscall submit module's (`host/src/program/syscall-submit.ts`), the memory-fill
  and memory-group access helpers' (`host/src/program/memory-fill.ts`,
  `host/src/program/memory-group-notification.ts`, whose caches the drain empties
  first), and the in-thread kernel's (`host/src/direct/`).
- The worker then drains them, as described below, before it closes, and the
  Worker supervisor calls `terminate()` only after the drain
  (`host/src/supervisor/supervisor.ts`). An exited thread's worker therefore ends
  within milliseconds, as on other engines, while its process runs on.

A memory group has a wider lifetime: another process in the same group can
allocate after one participant exits. The browser kernel worker entry
therefore reports `MEMORY_GROUP_PLATFORM_PROVISION_AT_CONSTRUCTION` on
JavaScriptCore (`host/src/kernel/browser/kernel-worker.ts`), and the kernel
creates each group's backing with its whole extent before any participant
binds. Test fixtures that drive a kernel worker directly report the same flag
(`host/test/support/fixture-memory-group.ts`). The group page allocator still
charges and zeroes individual payload allocations and never raises the
admitted maximum. This avoids shared `memory.grow` during participant teardown
without retaining every retired process Worker until the group ends. An
8192-page group has a 512 MiB backing buffer immediately; this is not proof of
resident usage or a memory saving. On other engines a group's backing starts
at one granule and grows.

Two costs meet here, and only one is this defect. WebKit reserves address space
for a shared memory's declared maximum in any case. Its developers call that
expected (https://bugs.webkit.org/show_bug.cgi?id=260017, closed as WONTFIX,
about growable `SharedArrayBuffer`s), so it stays when this workaround goes.
Creating the group's memory at its full size, instead of letting it grow, is
the workaround.

On WebKit, Sway and LÖVE computers booted from a partial shell image created
their group's backing at its 8192-page maximum and made no group-memory grow
while their clients forked and exited; on Chromium the same computers grew the
backing 32 and 37 times. Before fixtures reported the flag, the grouped
`dri-mapping-fork` probe grew its fixture's backing 13 times and crashed the
web content process with this defect's signature in one of six WebKit runs
(2026-12-13). Browser memory and resource checks remain
necessary. This policy has not yet established a fix for desktop IPC stalls.

Workers are never reused. Chromium, Firefox and the Node.js host keep
terminating thread workers at once.

Cost on WebKit: a process holds one idle worker (its VM and instance) for
every thread it has created, until the process exits or execs. A program
that keeps creating threads uses more memory over its life. dlclose'd side
modules also stay instantiated until their worker ends, and so does one small
generated module for each fork a thread makes from an on-demand program.

A narrow window remains at process exit: a thread still running can grow
memory while its siblings are being terminated. The faithful reproduction
below did not crash through 30 process exits per run with the workaround's
behavior.

The in-thread kernel (`docs/in-thread-kernel.md`) widens the exposure to the
kernel memory. Every process and thread worker that runs direct syscalls,
and every spare worker that prepares for one, holds a kernel instance and a
guest-memory bridge that import the kernel memory, and the kernel grows that
memory for as long as the computer runs. Retention covers these instances too
(`noteKernelMemoryInstance`, recorded in
`host/src/direct/direct-kernel-instance.ts`), so the collector never destroys
an unused prepared instance or one whose attach was refused.

Retention alone cannot cover worker teardown: a process worker ends at exit
while the kernel may still grow. So before a worker ends it drains
(`drainRetainedInstances` in `host/src/program/wasm-instance-retention.ts`): it
drops its instances and, keeping every memory they import alive, has them
collected until a `FinalizationRegistry` reports each one, driving the full
collection by cloning those memories' buffers ("How the drain gets its
collection" below). The worker posts its terminal fence first, so the
kernel reaps the process at once; it then drains, tells the Worker
supervisor (`kandelo_instances_drained`), and closes. The supervisor calls
`terminate()` only after that message (`docs/in-thread-kernel.md`, "Ending
Workers on JavaScriptCore"). A retiring spare drains its prepared instance
the same way. A drain takes 1-5 turns, typically under 40 ms.

## Evidence

All runs on macOS through `tests/runtime-workarounds/driver.mjs`, one
browser at a time.

`repro.html` (one grower worker; victim workers instantiate instances of
the memory and are terminated while it grows):

| Engine | Result |
|---|---|
| WebKit webkit-2359 (26.6) | crashed 27 / 27 (10 / 10 at 64 pages maximum, 10 / 10 at 1024, 5 / 5 each for Wasm-grow, `close()`, and one victim with one instance), each within about 1-2 s |
| WebKit, `maximum=1` (no grow possible) | 0 / 3 × 30 s, 7,468 teardowns |
| WebKit, `delta=0` (zero-page grows only) | no crash over about 2.1 billion `grow(0)` calls and 52,000 teardowns |
| Chromium 153.0.8010.12 | 0 / 3 × 60 s, 22,280 teardowns, 350,910 grows |
| Firefox 155.0 | 0 / 3 × 60 s, 10,736 teardowns, 169,092 grows |

`repro-faithful.html` mirrors Kandelo's browser topology: the page starts
one kernel worker; the kernel creates each process and pthread as a nested
module worker (never reused), with 16 MiB initial and 1 GiB maximum
memories and 4-page thread slots; threads bind one instance, report
quiescence and are terminated at once; the process grows from Wasm and asks
the kernel to grow from JavaScript; full processes exit and are replaced
with fresh memories.

| Engine and variant | Result |
|---|---|
| WebKit, as Kandelo behaved before this workaround | crashed 15 / 15 (10 with classic workers, 5 with module workers), both JavaScript and Wasm grow entries |
| WebKit, exited threads idle until process exit, instance dropped (`idle=1`) | crashed 5 / 5, the concurrent thread in a GC sweep in `~JSWebAssemblyInstance` |
| WebKit, exited threads idle and keeping their instance (`idle=1&retain=1`), the workaround | 0 / 10 × 60 s (5 classic, 5 module), 33,000-34,000 thread teardowns at process exit and about 38,000 grows per run |
| WebKit, everything grown before threads start (`pregrow=1`) | 0 / 5 × 60 s, 75,587 thread teardowns |
| Chromium 153.0.8010.12 | 0 / 3 × 60 s, 52,866 thread teardowns, about 41,000 grows |
| Firefox 155.0 | 0 / 3 × 60 s, 31,883 thread teardowns, about 41,000 grows |

An earlier version of the faithful page used classic workers, unlike
Kandelo, and crashed Firefox even with no grows. That is a separate Firefox
defect that only classic nested workers reach; see
[`docs/measurements/2026-10-28-firefox-nested-classic-worker-termination.md`](../../../docs/measurements/2026-10-28-firefox-nested-classic-worker-termination.md).

2026-12-19 runs (macOS, `tests/runtime-workarounds/driver.mjs` with the
Playwright release that ships each build). Playwright reports both
webkit-2388 and webkit-2405 as `27.2`, so the version string does not tell a
fixed build from an affected one.

| Build | Page | Result |
|---|---|---|
| webkit-2359 (Playwright 1.63, `26.6`) | `repro.html` | crashed 3 / 3 |
| webkit-2388 (Playwright 1.65, `27.2`, before the fix) | `repro.html`, `repro-faithful.html` | crashed 3 / 3 each |
| Safari 27.3.1 (2026-12-22, through safaridriver) | `repro.html?seconds=40` | no crash, 40,568 teardowns, 638,946 grows |
| webkit-2405 (Playwright 1.66, `27.2`, after the fix) | `repro.html` (terminate, close, wasm grow, gc), `repro-faithful.html` | 0 crashes in 17 runs, about 400,000 teardowns |

Probes for the workaround design (pages kept with the investigation, not in
the suite), all on webkit-2388 or webkit-2359:

| Probe | Result |
|---|---|
| Victims hold a Web Lock for life; the grower waits for each terminated victim's lock before growing | crashed 20 / 20: the lock is granted before the victim's instances are destroyed, so it is no teardown-complete signal |
| Victims drop their instances, keep the `WebAssembly.Memory`, allocate until a `FinalizationRegistry` reports every instance, then are terminated (or `close()`) while the grower grows | 0 / 13 crashed (about 4,100 teardowns per run, at most 12 rounds); control 3 / 3 crashed |
| A Worker spinning in a Wasm loop is terminated | its Web Lock is not released within 10 s (5 / 5, every build): `terminate()` does not stop a Wasm loop, so its VM is not destroyed while it spins |

### How the drain gets its collection

Source reading at WebKit `8ee68a3a15d3` (the parent of the fix): a grow
that adds pages walks the memory's `InstanceAnchor`s
(`SharedArrayBufferContents::tryGrow`) and, for each instance, reads its
`JSWebAssemblyMemory` cells (`updateMatchingCachedMemoriesConcurrently`).
`~JSWebAssemblyInstance` unregisters under the same lock, so the instance
itself is safe; the memory wrapper is not. VM teardown destroys block cells
before precise allocations (`MarkedSpace::lastChanceToFinalize`), so a
wrapper in a marked block always dies before every instance, and the grow
then reads a destroyed wrapper. A collection sweeps in the other order. So
the drain must have the instance collected while the wrapper is kept alive,
before the VM is torn down.

The wrapper that has to be kept is the one the instance imports. Each
delivery of a memory to a Worker makes its own `WebAssembly.Memory` object,
and a spare Worker receives the kernel memory twice: when it prepares its
kernel instance and again with its launch. The drain used to keep only the
second, so the prepared instance and the first could die in one collection.
That crashed the tab twice under Kandelo on webkit-2388 (2026-12-22), the
dying instance inside the drain's own collection. Each kernel instance is now
recorded with the memory object it imports (`noteKernelMemoryInstance`). A
page that gives each victim one memory twice crashed 3 / 3 within 0.4 s when
the drain kept only the other object, and 0 / 3 (20 s, about 610 drains each)
when it kept both.

Old instances die only in a full collection. Each `structuredClone` of a
`SharedArrayBuffer` makes a new wrapper over the same bytes, and the heap
charges it the buffer's whole length (`Heap::addReference`,
`ArrayBuffer::gcSizeEstimateInBytes`). A few clones per turn take the
Worker past its collection budget; the eden collection that follows does
not subtract dead buffers (`GCIncomingRefCountedSet::sweep`), so the next
one is full. The drain clones the buffer of every memory it keeps alive,
allocating nothing.

Standalone probes (no Kandelo code; kept with the investigation, not in the
suite):

| Probe | webkit-2388 | webkit-2405 |
|---|---|---|
| Drain by cloning every held memory's buffer, 16 MiB-1 GiB memories | 1-5 turns, at most 3 ms (41 drains; webkit-2359: 6 drains, 2-4 turns) | same (41 drains) |
| Same, 22 Workers at once, each with a 1 GiB memory | 66 / 66 drains in at most 2 ms; page RSS at most 193 MiB | same |
| Drain with real 4 MiB buffers, 1 GiB memory | about 5.5 GiB allocated, 1.7-2.0 s | same |
| No nudge, 1 GiB memory | not finished after 20 s (0 / 2) | 0 / 2 |
| Victims cloned-drained then terminated while another Worker grows their memory | 0 / 6 crashed (1 × 20 s, 5 × 60 s): 45,404 Workers ended, 46.5 million grows; webkit-2359 0 / 2 × 45 s | 0 / 2 × 30 s |
| Control: no drain | crashed 3 / 3 within 0.5 s; webkit-2359 2 / 2 | 0 / 1 |
| Control: instances dropped, memory kept, terminated at once | crashed 3 / 3 within 0.5 s | — |
| Victims let the collector destroy instance and memory together | crashed 3 / 3 | — |

Under Kandelo (2026-12-20, `benchmarks/run.ts --host=browser
--browser-runtime=webkit`, the whole suite of three rounds unless noted;
page RSS is the WebContent process, sampled every one or two seconds).
Kandelo runs the drain on every JavaScriptCore build, so runs on
Playwright's default webkit-2405 measure its cost, not the crash. The
MariaDB suite cannot show the crash: with instances dropped and not
collected, it passed 3 / 3 on webkit-2388, because Kandelo grows the kernel
memory too rarely. The probes above are the safety evidence.

| Drain | Result |
|---|---|
| Forced with real 4 MiB buffers (before this design) | at `mariadbd` exit 22 threads and the main Worker drain at once, up to 3.2 GiB each; the page reaches about 17 GiB and WebKit kills it ("Out of memory" constructing the next process memory) |
| Same, one Worker of the page at a time (a Web Lock) | still about 17 GiB within 5 s |
| Waiting for the collector, fence after the drain (`mariadb-aria`) | 0.3-46 s per Worker; MariaDB's start times out (120 s) waiting for its bootstrap's exit |
| Waiting for the collector, fence before the drain | passes; mean page RSS 3.97-3.99 GiB, peak 7.9-8.0 GiB (two runs); spares that hold a prepared instance make destroy wait about 15 s |
| Clone drain, fence after the drain, spares prepared | passes; drains mean 37-41 ms, slowest 276 ms; mean RSS 4.42-4.47 GiB, peak 8.9-9.1 GiB (two runs) |
| Clone drain, fence before the drain, spares prepared (the workaround) | passes; about 640 drains per run, mean 38-40 ms, slowest 276 ms; mean RSS 3.54-3.75 GiB, peak 8.2-8.6 GiB (three runs); destroy 6-9 ms |
| The workaround on webkit-2388 (`mariadb-aria`) | passes; 130 drains, mean 3.8 ms, slowest 48 ms |
| develop, no in-thread kernel | mean RSS 3.18 GiB, peak 6.3-6.5 GiB (two runs) |

The drain depends on its `FinalizationRegistry` staying reachable: one that
is collected reports nothing. Until 2026-12-24 a module variable that nothing
read held it, and production bundles (Vite 8.4.4) dropped that variable. Many
drains then never finished: when `fork` failed with `ENOMEM`, after 20-60
programs on webkit-2405, 31 of 35 process Workers were still alive in one run
and 29 of 50 in another, each keeping its process's 1 GiB reservation. The
development server, which the browser suites use, keeps the variable and did
not show it.
`keepReachable` (`host/src/program/keep-reachable.ts`) holds the registry now;
`apps/browser-demos/test/bundled-process-churn.spec.ts` runs a production
build.

A drain also never ends if something in the Worker still reaches an instance.
That has happened twice to every program with a shared library: a closure kept
for the library's module had been made in a scope that also held the program's
exports. `fork` failed with `ENOMEM` after about thirty such processes on
webkit-2405. The first repair (2026-12-28) made the closure in a function of
its own. Then a change, found before it was merged, left that function with a
single caller, and the production bundle (terser) moved it back into the
loader. The development server does not move functions, so only a production
build showed the second case. Nothing makes a closure for the module now
(`registerDecodedWasmModuleReflection` in `host/src/program/wasm-module-reflection.ts`).
`bundled-process-churn.spec.ts` covers a program with a library too. Its short
cases need three programs instead of a hundred: they wait until every Worker of
the computer has ended, as `ended-workers.spec.ts` does.
`apps/browser-demos/test/ended-workers.spec.ts` covers the other kinds of
programs that keep instances in their own way: it waits until no Worker holds
the Web Lock that each one shares while it exists (`holdWorkerExistsLock`).
Do not take instances that outlive several full collections for such a leak:
in two runs of about 2,000 drains each, 16 and 20 had instances that outlived
four. The 20, which were followed to their end, all ended within a second.

No JavaScript-observable signal is ordered after a terminated Worker's VM
destructor (WebCore source at 8ee68a3a15d3: Web Locks, OPFS handles and
BroadcastChannel are released in `prepareForDestruction`, before
`clearScript()` destroys the VM; the parent's `Worker` object is
collectable from `terminate()` on; `MessagePort` has no close event).

## Known gaps that remain

**A Worker that never returns to JavaScript never drains, so it is never
ended.** Closed for ordinary programs
(https://github.com/Automattic/kandelo/issues/2127). The drain runs when
the Worker leaves Wasm. A thread that computes, or sleeps in its own
`memory.atomic.wait`, makes no system call at which to leave, and
`terminate()` would not stop it
([`JSC-TERMINATE-WASM-LOOP`](../JSC-TERMINATE-WASM-LOOP/entry.md)). On
JavaScriptCore the host now adds checks to the programs it loads, so such
a thread leaves Wasm once it is retired and then drains as above. The
drain is unchanged. What remains:
- a program the host could not add checks to, which the console reports;
- a Worker whose instances stay reachable by mistake, which the drain
  reports.

**Bun before 1.5.0 is affected and has no workaround.** The page's script in
terminate mode ends Bun 1.4.4 with a segmentation fault at `0x10` within
seconds, 2 / 2 (2026-12-22) and 3 / 3 (2026-12-24); in gc mode it survived
2 / 2. The Node host, which Bun uses,
ends each Worker with `terminate()` and has no drain. Kandelo under Bun, with
a program that starts 300 threads while another maps memory, ended Bun itself
in 3 of about 160 runs. Node.js is not affected.

Bun 1.5.0 (2026-12-18) is built from a WebKit that contains 2bde8cfd8ecd. The
same script survived 3 / 3 runs of 45 s there, about 296,000 Workers ended and
4.7 million grows. Moving the dev shell to it closes this gap without a
workaround; nixpkgs had 1.4.5 on 2026-12-24. Kandelo itself has not been run
on Bun 1.5.0.

## Why this is not a Kandelo defect

`repro.html` and `repro-faithful.html` contain no Kandelo code: plain
JavaScript and a hand-written Wasm module importing the memory. They crash
WebKit with the signature seen under Kandelo, and Chromium and Firefox run
`repro.html` clean.

## Draft upstream report

Not needed: bug 330591 reports the same crash and is fixed. The draft is kept
as a record.

Title: Crash in `JSWebAssemblyInstance::updateMatchingCachedMemoriesConcurrently`
when growing a shared WebAssembly.Memory while another worker destroys an
instance of it.

Product: WebKit, component JavaScriptCore.

Steps: serve `repro/` with `Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Embedder-Policy: require-corp`, open `repro.html`.

Expected: the page runs 60 s and reports `not-reproduced`.

Actual: the web content process crashes within seconds (SIGSEGV at `0x10`,
stack above). Reproduces on Playwright webkit-2359 (26.6), macOS.

## Removal criteria

A released Safari (and the WebKit builds Kandelo supports) that runs
`repro.html` and `repro-faithful.html` without crashing. Then remove
`host/src/program/wasm-instance-retention.ts` and its call sites, the
`drainBeforeEnding` branches in `host/src/program/browser/program-worker.ts` and
`terminateAfterFence` in `host/src/supervisor/supervisor.ts`, and
`holdWorkerExistsLock` with its spec.

Also let memory groups grow on WebKit as they do elsewhere: drop
`MEMORY_GROUP_PLATFORM_PROVISION_AT_CONSTRUCTION` from
`host/src/kernel/browser/kernel-worker.ts` and
`host/test/support/fixture-memory-group.ts`, then the flag itself from
`crates/runtime-core/src/memory_group.rs` and `tools/xtask/src/dump_abi.rs`.
This also needs
[`JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE`](../JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE/entry.md)
fixed in every supported Safari, or its size check applied to the helpers that
are instantiated on a group's backing. That entry leaves them out because the
backing never grows on WebKit today, and Safari 27.3.1 still has that defect.

Then retire this entry.
