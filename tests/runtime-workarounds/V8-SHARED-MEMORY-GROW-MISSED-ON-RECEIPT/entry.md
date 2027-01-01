# V8-SHARED-MEMORY-GROW-MISSED-ON-RECEIPT

Status: confirmed on Node 24.22.1 (V8 13.6), macOS. Playwright's Chromium
160, Firefox 162 and WebKit 27.2 do not have it. Not filed.

## Defect

A worker receives a shared `WebAssembly.Memory` in a message while another
worker grows that memory. The receiver can then keep the size from before the
grow, in the memory's `buffer` and in every instance that imports it, until
the memory next grows:

| Operation | Result |
|---|---|
| Loads and stores | correct |
| `memory.size`, `memory.buffer` | too small |
| `memory.fill` (`memory.copy` was not tried) | traps on valid addresses past the old size |

The threads proposal makes `memory.size` and bounds checks of a shared memory
follow its growth in sequentially consistent order, so an instance may not
miss a grow that finished before its code ran.

## Cause, from V8 source

V8 keeps a list of the isolates that share a memory. A grow asks each of them
to refresh its size. `ValueDeserializer::ReadWasmMemory` first reads the
buffer, with its size at that moment, and only then adds the isolate to the
list (`GlobalBackingStoreRegistry::AddSharedWasmMemoryObject`). A grow in
between reaches nobody. Read on V8's main branch on 2026-12-27, where
comments say that a stale buffer is now refreshed when it is used, which fits
Chromium 160 not having the defect. The version with the change was not looked
up.

## Why Kandelo is affected

Every program and thread runs in a Worker of its own, which receives the
kernel's memory to run system calls itself. Its first system call allocates in
that memory, with the kernel lock held. On a new computer the first program's
call grows the memory, so a program that starts at the same moment could find
its memory in the new part. The kernel's `memory.fill` then trapped, which
poisons the lock and stops the whole computer ("the kernel lock is poisoned").

A thread receives its program's memory, which other threads grow with `mmap`
or `malloc`, and so does a `vfork` child. Threads had the workaround since
#1188.

Seen once in the test suite, then reproduced: 8 processes on a busy host system
each started new computers with six programs at once.

| Kandelo | Computers that stopped |
|---|---|
| without the workaround for the kernel's memory | 4 of 960 |
| with it | 0 of about 4,300 |

## Workaround and its cost

`synchronizeReceivedSharedWasmMemory`
(`host/src/program/shared-wasm-memory-growth.ts`) calls `memory.grow(0)` once for each
memory a Worker receives, before anything uses it. That adds no memory and
refreshes the size. The isolate is on V8's list by then, so it hears of every
later grow. It costs one call per message that carries a memory.

It runs for the memory of every program and thread, and for the kernel's
memory (`synchronizeReceivedKernelMemory`), except on JavaScriptCore in
browsers, where a gate keeps grows and new instances apart
([`JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`](../JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN/entry.md)).
A Worker in a memory group does the same in `GroupedWorkerRuntime`.

## Evidence

`repro/repro.mjs` on Node 24.22.1, on a busy host system: three stale receivers
within 300 to 2,100 deliveries in each of five runs. The largest gap seen was
a receiver that kept 1 page of 128.

Controls:

- With `?refresh=1`, which calls `memory.grow(0)` on receipt: none in 7,500.
- `repro.html`, the same script as a page, one run of 7,500 deliveries each in
  Chromium 160.0.8195.19 (two runs), Firefox 162.0 and WebKit 27.2: none.

## Why this is not a Kandelo defect

The reproduction has no Kandelo code. It reads `memory.size` only after the
other worker's last grow has returned, so no timing assumption is involved.

## Draft upstream report

Not filed. A person files it, after running the reproduction. Since current
V8 seems to have a fix, the useful report is to Node, asking for a backport to
release line 24.

Title: A worker can miss a grow of a shared WebAssembly.Memory it is just
receiving

Component: nodejs/node, worker_threads and V8.

Steps: run `node repro.mjs` in `repro/`. Expected: `not-reproduced`. Actual:
`reproduced`, with a receiver whose `memory.size` is smaller than the memory
and whose `memory.fill` traps at an address where a store works.

## Removal criteria

No supported Node release reproduces it. Then delete the calls of
`synchronizeReceivedSharedWasmMemory` and `synchronizeReceivedKernelMemory`,
both functions and their tests.
