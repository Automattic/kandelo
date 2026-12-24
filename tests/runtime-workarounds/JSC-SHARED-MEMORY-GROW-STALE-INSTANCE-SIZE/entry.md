# JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE

Status: confirmed on Safari 27.3.1, Bun 1.4.4 and Playwright WebKit builds
webkit-2359 and webkit-2388, macOS. Fixed upstream; no released Safari has
the fix. Not filed.

## Defect

An instance keeps a copy of the size of its first memory. When another
thread grows a shared `WebAssembly.Memory` while the instance is being
created, the copy can keep the old size. The instance then behaves as
follows until the memory next grows:

| Operation | Result |
|---|---|
| Loads and stores | correct |
| `memory.size` | too small |
| `memory.copy`, `memory.fill` in the top compiler tier (OMG) | trap on valid addresses past the old size |
| The same in the lower tiers, `memory.init`, `memory.grow` | correct |

The threads proposal makes `memory.size` and bounds checks of a shared
memory follow its growth in sequentially consistent order, so an instance
may not miss a grow that finished before its code ran.

## Cause, from WebKit source

Read at WebKit 8ee68a3a15d3, the fix's parent.
`JSWebAssemblyInstance::setMemory` stores the size in `m_cachedMemory0Size`
and then calls `BufferMemoryHandle::registerInstance`, which takes the
memory's lock. A grow holds that lock while it changes the size and updates
every registered instance. An instance that reads the size and then waits for
the lock registers after the grow has updated the others, and keeps the old
value.

Only the first memory (index 0) has such a copy. Loads and stores check
against the memory's fixed mapped capacity, and the hardware protection
beyond the current size catches the rest, so they are correct. Bulk
operations in the interpreter and the BBQ tier, and every operation on
another memory index, read the live size.

| WebKit | Window |
|---|---|
| `safari-7624.5.3.10-branch` | absent: `registerInstance` updates the copy under the lock |
| `safari-7625.2.8.18-branch`, `safari-7626.1.17.18-branch` | present |
| 2bde8cfd8ecd (327337@main, 2026-11-19, https://bugs.webkit.org/show_bug.cgi?id=330591) | fixed: registers first, then reads the size under the lock |

WebKit's test for the fix is
`JSTests/wasm/stress/shared-grow-while-instantiating.js`.

## Why Kandelo is affected

A pthread starts by creating an instance of the program on the process's
memory while the process's other threads run. The kernel Worker grows that
memory for their `brk` and `mmap` calls, and guest code can grow it with
`memory.grow`. A side module loaded by `dlopen` and a `vfork` child are
created the same way. libc and compiled code use `memory.copy` and
`memory.fill` throughout (MariaDB has about 5,000 of them), so a new thread
that receives a freshly mapped block could die with SIGSEGV on it.

Reproduced in Kandelo with an ordinary C program that creates threads while
another thread calls `mmap` (300 threads per run, a map about every 2 ms on
WebKit and 0.5 ms on Bun):

| Build | Threads that start with an old size | Runs that end in SIGSEGV |
|---|---|---|
| webkit-2388, no workaround | 2 of 900 | 1 of 8 |
| webkit-2388 with the workaround | 0 of 9,000 | 0 of 30 |
| webkit-2405 (fixed) | 0 of 2,400 | 0 of 8 |
| Bun 1.4.4, no workaround | not counted | 18 of 61 |
| Bun 1.4.4 with the workaround | 0 of 12,000 | 0 of 40 |

## Workaround and its cost

`host/src/instance-memory-size.ts` wraps every instantiation on process
memory that another thread can grow meanwhile: a pthread's program instance,
a side module, a forked child's program instance (a `vfork` child shares its
parent's memory), generated fork resume code that imports the program's
memory, the syscall submit module, and the kernel Worker's memory-fill
helper.

1. It calls `memory.grow(0)`, which returns the true size, before and after
   the instantiation. Sizes only increase, so equal answers prove that the
   instance read that same size. The instance is registered by then, so
   later grows update it.
2. If the answers differ, it creates the instance again. Each repeat needs
   another grow, and the memory has a maximum, so this ends. The replaced
   instance is retained for the Worker's drain like any other
   ([`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`](../JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/entry.md)).

So creating an instance must not run program code. A thread's module already
has no start section, and fork instrumentation leaves none in a program or
side module. Another side module can have one (wasm-ld's
`__wasm_init_memory`), which the engine would run during each instantiation.
On JavaScriptCore the loader therefore compiles such a module without its
start section and calls the start function itself, once, in the instance it
keeps (`withDeferredStart` in `host/src/dylink.ts`). `dlopen` behaves the
same at every memory size, including when the memory becomes full meanwhile.

An in-thread kernel instance imports the kernel memory, which has its own
gate on WebKit (`crates/kernel/src/memory_grow.rs`). Bun uses the check above
for it instead: the Node host can `terminate()` a Worker at any point, and
one ended while counted in the gate blocked every later kernel grow.

Not wrapped, because no grow can overlap: the first instance of a new process
image, whose memory no other thread has yet, and helpers on a memory group's
backing, which has its whole extent from the start on JavaScriptCore. The
in-thread kernel's guest-memory bridge imports process memory as its second
memory, which has no copy of the size.

Cost on JavaScriptCore: two `memory.grow(0)` calls per instance (about 20 ns
together, for an instantiation of about 2 µs), a second instantiation when a
grow overlapped (about 2% of the threads in the program above), and one more
compilation for each side module that has a start section (about 4 ms per
MB). Other engines test
one constant and create the instance: 1-4 ns on Node.js 24, Chromium 160 and
Firefox 162.

Alternatives considered:

- **Correct the instance with a grow by one page.** A grow that adds pages
  updates every registered instance. It cannot help when the memory is full,
  and each page taken is missing from what the program's own `memory.grow`
  can still get.
- **Ask the instance for its size.** It needs an export added to every
  program and side module. Comparing the memory's size needs none, and only
  repeats a little more often.
- **Send guest `memory.grow` through an import and gate it.** It needs every
  program rebuilt or rewritten, does nothing for programs already built, and
  makes the kernel Worker wait for process Workers. It is also not where the
  grows come from: of twelve built programs checked, MariaDB, PHP, Python,
  Vim, Bash and coreutils contain no `memory.grow`, and Node.js,
  SpiderMonkey, Clang and wasm-ld contain one each.
- **Give the memory its full size at the start.** WebKit reserves the maximum
  either way (one tab held 24 full memories of 1 GiB). But a fork reads the
  parent's whole memory to skip zero pages, and reading an untouched page
  commits it: about 170 ms, and 1.1 GiB resident, for 1 GiB. A program's own
  `memory.grow` would always fail.

## Evidence

`repro.html`, one browser at a time, macOS, 2026-12-22:

| Engine | Stale instances | Use of a stale instance |
|---|---|---|
| Safari 27.3.1 | 87 of 14,774 | load and store correct; fill and copy trap |
| WebKit webkit-2388 | 88 of 13,851 | the same |
| WebKit webkit-2359 | 113 of 59,693 | the same |
| WebKit webkit-2388, no grows (`grow=0`) | 0 of 320,000 | |
| WebKit webkit-2405 (fixed) | 0 of 12,773 | |
| Chromium 160.0.8195.19 | 0 of 70,978 | |
| Firefox 162.0 | 0 of 2,861 | |

The rate depends on the page and the machine's load: earlier versions of the
page gave 1% to 17%.

Bun, `repro.mjs` (the page's script), macOS, 2026-12-22:

| Version | Stale instances |
|---|---|
| Bun 1.4.4 (the dev shell's) | 1,495 of 12,791; 984 of 9,194; 859 of 9,453 |
| Bun 1.4.4, no grows (`grow=0`) | 0 of 320,000 |
| Bun 1.3.6 | 0 of 4,235; 0 of 5,241 |

Probes for the workaround (pages kept with the investigation, not in the
suite):

| Probe | Result |
|---|---|
| Instances whose size the two `memory.grow(0)` calls called unchanged | none had an old size, in 106,611 instances on webkit-2359 and webkit-2388 and 170,145 on Safari 27.3.1 |
| Process memory as the module's second memory, webkit-2388 | 0 of 13,432 |

Every repeat was also forced: a temporary build grew the memory during the
first two attempts of each instantiation on every engine. The host tests and
browser specs for threads, `dlopen`, `vfork` and fork then failed only where
they count memory pages or engine calls.

`apps/browser-demos/test/instance-memory-size.spec.ts` runs the host's own
wrapper under the same load. On webkit-2388 with the check switched off it
counts 249 and 148 old sizes and fails. With the check it counts none on
webkit-2359, webkit-2388, webkit-2405, Chromium 160 and Firefox 162.
`host/test/dylink.test.ts` loads side modules while the memory grows, up to
its maximum.
`host/test/wasm-instance-retention.test.ts` fails when an instantiation on
process memory neither uses the wrapper nor says why it needs none.

### A separate defect with the same symptom

Optimized code can also use an old size without any instantiation. When a
function runs `memory.size`, waits for an atomic to change and then runs
`memory.fill`, JavaScriptCore can check the fill against the size it read
before the wait, and trap on memory grown meanwhile. A page with no Kandelo
code reproduces it on webkit-2388, webkit-2405 (so the fix above does not
cover it) and Safari 27.3.1, 19 of 20 times each. The function must read
`memory.size` itself; without that read it does not reproduce.

No program built for Kandelo so far can meet it. In the newest build of each
cached package (201 modules, 2026-12-22), the only functions that combine the
three are libc's system-call functions. They copy only to and from ranges
they checked against the size they read. They are at least 1,796 bytes long,
and JavaScriptCore inlines no function over 500 bytes
(`wasmInliningMaximumWasmCalleeSize`), so no caller shares their old size. A
program that calls `__builtin_wasm_memory_size` itself before it waits could
still meet it. Kandelo does not work around it, so it has no entry of its
own.

## Why this is not a Kandelo defect

`repro.html` contains no Kandelo code: plain JavaScript and a small Wasm
module (`probe.wat`). `repro.mjs` runs the same script. They reproduce on
released Safari and Bun and not on Chromium, Firefox, or the WebKit build
with the upstream fix.

## Draft upstream report

Not filed. The defect is fixed on WebKit main, so a report could only ask for
the fix to reach a release.

Title: Instance created during a shared WebAssembly.Memory grow keeps the old
memory size (fixed by 327337@main; still in Safari 27.3.1).

Product: WebKit, component JavaScriptCore.

Steps: serve `repro/` with `Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Embedder-Policy: require-corp`, open `repro.html`.

Expected: `not-reproduced`.

Actual: within about a second, `reproduced`: `memory.size` in some instances
is smaller than the size `memory.grow(0)` returned before it, and
`memory.fill` and `memory.copy` trap at valid addresses.

## Removal criteria

Every Safari Kandelo supports and the dev shell's Bun have WebKit
2bde8cfd8ecd and run the reproduction without reproducing. Then remove
`host/src/instance-memory-size.ts`, `withDeferredStart` and the repeat in
`instantiateOnKernelMemory`, call `create` directly at the call sites, drop
the browser spec, the overlapping-grow cases in `host/test/dylink.test.ts`
and the `NO_OTHER_THREAD_GROWS` audit, and retire this entry.
