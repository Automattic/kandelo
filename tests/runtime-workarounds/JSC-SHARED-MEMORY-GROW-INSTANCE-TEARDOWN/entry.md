# JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN

Status: confirmed on Playwright WebKit build webkit-2359 (reported as
26.6) on macOS. Released Safari has not been checked. Not filed.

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
references to the underlying memories. Neither public Safari release branch
(`safari-7624.5.3.10-branch`, `safari-7625.2.8.18-branch`) contains it, and
no cherry-pick was found, so released Safari is presumed affected. The same
fix closes a second window: an instance records its memory's size before it
registers on the memory, so a grow in between leaves it a stale size.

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
`isJavaScriptCoreUserAgent` in `host/src/runtime-memory-profile.ts`, the
same check that selects JSC's process-memory budget):

- Browser process and thread workers keep every instance bound to process
  memory reachable until the worker ends (`host/src/wasm-instance-retention.ts`,
  recorded in `host/src/worker-main.ts` and `host/src/dylink.ts`), so the
  garbage collector never destroys one while the process can still grow.
- An exited thread's worker no longer closes itself
  (`host/src/worker-entry-browser.ts`). The kernel worker reclaims the
  thread's slot and channel at `memory_quiescent` as before, but keeps the
  idle worker and terminates it with its process: at exit, exec, forced
  termination, destroy, or a fatal kernel failure
  (`host/src/browser-kernel-worker-entry.ts`).

A memory group has a wider lifetime: another process in the same group can
allocate after one participant exits. The browser kernel worker entry
therefore reports `MEMORY_GROUP_PLATFORM_PROVISION_AT_CONSTRUCTION` on
JavaScriptCore (`host/src/browser-kernel-worker-entry.ts`), and the kernel
creates each group's backing with its whole extent before any participant
binds. Test fixtures that drive a kernel worker directly report the same flag
(`host/test/support/fixture-memory-group.ts`). The group page allocator still
charges and zeroes individual payload allocations and never raises the
admitted maximum. This avoids shared `memory.grow` during participant teardown
without retaining every retired process Worker until the group ends. An
8192-page group has a 512 MiB backing buffer immediately; this is not proof of
resident usage or a memory saving.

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
modules also stay instantiated until their worker ends.

A narrow window remains at process exit: a thread still running can grow
memory while its siblings are being terminated. The faithful reproduction
below did not crash through 30 process exits per run with the workaround's
behavior.

The in-thread kernel (`docs/in-thread-kernel.md`) widens the exposure to the
kernel memory. Every process and thread worker that runs direct syscalls,
and every spare worker that prepares for one, holds a kernel instance and a
guest-memory bridge that import the kernel memory, and the kernel grows that
memory for as long as the machine runs. Retention covers these instances too
(`noteKernelMemoryInstance`, recorded in
`host/src/direct/direct-kernel-instance.ts`), so the collector never destroys
an unused prepared instance or one whose attach was refused. It cannot cover
worker teardown: a process worker ends at exit while the kernel may still
grow. A probe in which one thread grew the kernel memory by about 125 MiB in
64 KiB tmpfs writes while its process forked and reaped about 226 children,
each attaching a kernel instance and ending its worker, did not crash in
three WebKit runs (2026-12-18). Kandelo grows the kernel memory far less
often than the reproduction grows its memory, so this is a narrow window,
not an absence of the defect.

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
| webkit-2405 (Playwright 1.66, `27.2`, after the fix) | `repro.html` (terminate, close, wasm grow, gc), `repro-faithful.html` | 0 crashes in 17 runs, about 400,000 teardowns |

Probes for the workaround design (pages kept with the investigation, not in
the suite), all on webkit-2388 or webkit-2359:

| Probe | Result |
|---|---|
| Victims hold a Web Lock for life; the grower waits for each terminated victim's lock before growing | crashed 20 / 20: the lock is granted before the victim's instances are destroyed, so it is no teardown-complete signal |
| Victims drop their instances, keep the `WebAssembly.Memory`, allocate until a `FinalizationRegistry` reports every instance, then are terminated (or `close()`) while the grower grows | 0 / 13 crashed (about 4,100 teardowns per run, at most 12 rounds); control 3 / 3 crashed |
| A Worker spinning in a Wasm loop is terminated | its Web Lock is not released within 10 s (5 / 5, every build): `terminate()` does not stop a Wasm loop, so its VM is not destroyed while it spins |

No JavaScript-observable signal is ordered after a terminated Worker's VM
destructor (WebCore source at 8ee68a3a15d3: Web Locks, OPFS handles and
BroadcastChannel are released in `prepareForDestruction`, before
`clearScript()` destroys the VM; the parent's `Worker` object is
collectable from `terminate()` on; `MessagePort` has no close event).

## Known gaps that remain (open, deferred until after #2084)

These are not covered by the workaround above. Each is a real exposure on
JavaScriptCore builds without WebKit 2bde8cfd8ecd, which as far as public
sources show includes every released Safari.

1. **Process memory: a new instance can start with a stale memory size**
   (https://github.com/Automattic/kandelo/issues/2126).
   The kernel memory's grow gate (`crates/kernel/src/memory_grow.rs`) keeps
   kernel-memory grows away from instantiations, but process memory has no
   such gate: guest code grows it directly with `memory.grow`, which
   Kandelo cannot hold back. When a process creates a pthread (or loads a
   side module) while another of its threads grows the memory, the new
   instance can record the size before the grow and register on the memory
   after it, keeping the smaller size. Code in that instance can then trap
   on a valid address, which ends the guest process with a fatal signal.
   The tab does not crash. This predates the in-thread kernel. Possible
   directions: route guest growth through a host or kernel call that can be
   gated, check the instance's view of the size after instantiating and
   re-instantiate when it is stale, or make `memory.grow` itself go through
   an import. None is implemented.

2. **A Worker that never returns to JavaScript never drains, so it is never
   ended** (https://github.com/Automattic/kandelo/issues/2127). The drain runs when the Worker leaves Wasm: at a syscall on a
   retired channel, a trap, or the end of its program. A Worker spinning in
   guest code that makes no further syscall, or waiting with a raw
   `memory.atomic.wait` outside a syscall, never gets there. Kandelo then
   keeps it running rather than terminate it, because terminating it could
   destroy its instances while the memory grows. It keeps its CPU time and
   memory until its machine is destroyed. Calling `terminate()` would not
   stop it anyway: WebKit does not interrupt a Wasm loop on `terminate()`
   (see Evidence), so this is the same cost Kandelo already pays on WebKit
   for a killed compute-bound process, now explicit. The process itself is
   dead in the kernel (its exit status, `waitpid` and resources are
   handled); only the Worker remains. A Worker whose instances stay
   reachable by mistake shows the same symptom, with a console warning from
   the drain.

## Why this is not a Kandelo defect

`repro.html` and `repro-faithful.html` contain no Kandelo code: plain
JavaScript and a hand-written Wasm module importing the memory. They crash
WebKit with the signature seen under Kandelo, and Chromium and Firefox run
`repro.html` clean.

## Draft upstream report

Not filed.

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
`host/src/wasm-instance-retention.ts` and its two call sites, the
`instancesOutliveThreads` branch in `host/src/worker-entry-browser.ts`, and
`exitedThreadWorkers` in `host/src/browser-kernel-worker-entry.ts`, and
retire this entry.
