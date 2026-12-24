# JSC-OMG-REUSES-MEMORY-SIZE-ACROSS-ATOMICS

Status: confirmed on Safari 27.3.1, Bun 1.4.4 and 1.5.0, and Playwright
WebKit builds webkit-2359, webkit-2388 and webkit-2405, macOS. Not fixed on
WebKit main 28ef9f5c7fba (2026-12-24, by reading the source). Not filed.
Kandelo has no workaround.

## Defect

A function reads `memory.size` of a shared memory. It then learns through an
atomic load that another thread has grown the memory. In code compiled by
JavaScriptCore's top tier (OMG), the function keeps using the size it read
first:

| Next operation in the same function | Result |
|---|---|
| `memory.size` | the old size |
| `memory.fill`, `memory.copy` into the new pages | trap, "Out of bounds memory access" |
| Loads and stores in the new pages | correct |

The threads proposal orders these events: the grow happened before the atomic
store, which happened before the atomic load that saw it. The later size and
bounds checks must therefore include the new pages.

The old size is never larger than the real one, because a memory cannot
shrink. The defect rejects valid accesses; it does not let an invalid access
through.

### What does and does not trigger it

Measured on webkit-2388, webkit-2405 and Bun 1.4.4, 20 calls each. Every
result was 20 of 20 or 0 of 20.

| Between the first `memory.size` and the fill or copy | Wrong |
|---|---|
| Repeated atomic loads (a spin) | 20 / 20 |
| The same spin in a small function, which the engine inlines | 20 / 20 |
| `memory.atomic.wait32`, then an atomic load | 0 / 20 |
| The spin in a JavaScript function the module calls | 0 / 20 |
| A spin, with `memory.grow(0)` instead of the first `memory.size` | 0 / 20 |
| A spin, with a fill or copy instead of the first `memory.size` | 0 / 20 |
| A spin, with nothing before it | 0 / 20 |

So the function, or one inlined into it, must contain `memory.size` itself. A
blocking wait, a call that is not inlined, a grow, a fill or a copy in between
makes the engine read the size again.

## Cause, from WebKit source

Read at WebKit main 28ef9f5c7fba, `wasm/WasmOMGIRGenerator.cpp`.
`addCurrentMemory`, `emitMemoryFill` and the `memory.copy` equivalent load the
instance's `m_cachedMemory0Size` and mark the load with the abstract heap
`JSWebAssemblyInstance_cachedMemory0Size`. Atomic loads, stores and
read-modify-writes are marked as touching only `WebAssemblyMemory`. The
optimizer may therefore treat the cached size as unchanged by an atomic, and
it merges the second load of the size with the first. `memory.atomic.wait` is
compiled as a call, which may change any heap, so the size is loaded again
after it.

This is separate from
[`JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE`](../JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE/entry.md),
where the cached value itself is wrong. Here it is right and the code does
not read it. WebKit's fix for that defect (2bde8cfd8ecd) does not change this
one: webkit-2405 and Bun 1.5.0 have the fix and still reproduce.

## Why Kandelo is affected

A process's threads share one memory, which grows while they run. In C, this
is enough once the engine has optimized the function:

```c
size_t pages = __builtin_wasm_memory_size(0);
char *block;
while (!(block = atomic_load(&published))) {}  /* another thread's mmap */
memset(block, 0, 65536);                       /* may trap */
```

The trap would end the process with SIGSEGV, as it does for the sibling
defect. This has not been reproduced in a Kandelo program.

Nothing built for Kandelo is known to meet it. In the newest build of each
cached package (201 modules, 2026-12-22), `memory.size` occurs only in:

- **libc's system-call functions.** They copy only to and from ranges they
  checked against the size they read. They are at least 1,796 bytes long, and
  JavaScriptCore inlines no function over 500 bytes
  (`wasmInliningMaximumWasmCalleeSize`), so no caller shares their size.
- **The kernel's `brk` and `mmap`**, and an export that only returns the size.
  The kernel's memory is shared too. In the kernel built on 2026-12-24, both
  either grow the memory after the read, which reloads the size, or go on to
  deliver signals, unlock and return. Reading the source and the disassembly
  showed no later copy into memory another thread added; this is not a proof.

Ordinary C code uses `malloc` and `mmap` and never reads `memory.size`. The
code at risk calls `__builtin_wasm_memory_size` (or its equivalent in another
language) and then spins on an atomic, such as a custom allocator or a
language runtime that manages Wasm memory itself.

## Workaround and its cost

None. Kandelo would have to rewrite `memory.size` in every program, for
example to `memory.grow(0)`, which does not reproduce but takes the memory's
lock on each read. No known program would gain from it.

An affected program can avoid the defect itself: read the size with
`__builtin_wasm_memory_grow(0, 0)`, or wait with a futex or a pthread
condition variable instead of a spin.

## Evidence

`repro.html` on macOS, 20 rounds per operation:

| Runtime | `fill` | `copy` | `size` | Control (`fillOnly`) |
|---|---|---|---|---|
| Playwright webkit-2359, webkit-2388, webkit-2405 | 20 | 20 | 20 | 0 |
| Bun 1.4.4, Bun 1.5.0 (3 runs) | 20 | 20 | 20 | 0 |
| Chromium 160 | 0 | 0 | 0 | 0 |
| Firefox 162 | 0 | 0 | 0 | 0 |

Safari 27.3.1 was run on 2026-12-22 with an earlier version of the page, whose
function filled and copied in a loop after the spin: 19 of 20 calls trapped,
and none did without the first `memory.size`. The current page has not been
run there: on 2026-12-24 `safaridriver` could not start a session.

## Why this is not a Kandelo defect

`repro.html` contains no Kandelo code: plain JavaScript and a small Wasm
module (`probe.wat`). `repro.mjs` runs the same script in Bun. The order of
the grow and the use is fixed by atomics, not by timing. Chromium and Firefox
run the same module correctly, and WebKit does too without the first
`memory.size`.

## Draft upstream report

Not filed.

Title: [JSC][Wasm] OMG reuses a shared memory's size across atomic operations;
memory.fill and memory.copy trap on valid addresses.

Product: WebKit, component JavaScriptCore.

Summary: OMG loads `m_cachedMemory0Size` for `memory.size` and for the bounds
checks of `memory.fill` and `memory.copy`, in the abstract heap
`JSWebAssemblyInstance_cachedMemory0Size`. Atomic accesses are decorated with
`WebAssemblyMemory` only, so a load of the size before an atomic load is
reused after it. If the atomic load observed a store made after another thread
grew the memory, the size must include the grow.

Steps: serve `repro/` with `Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Embedder-Policy: require-corp`, open `repro.html`.

Expected: `not-reproduced`.

Actual: `reproduced`, every round: the second `memory.size` returns the old
size, and `memory.fill` and `memory.copy` throw "Out of bounds memory access"
at a valid address.

Possible fix: for a shared memory, let atomic accesses and fences also
invalidate the cached size.

## Removal criteria

There is no workaround to remove. When a released Safari and Bun run the
reproduction without reproducing, remove the known limitation in
`docs/browser-support.md` once every Safari Kandelo supports has the fix, and
retire this entry.
