import { noteProcessMemoryInstance } from "./wasm-instance-retention";
import { isJavaScriptCoreRuntime } from "../shared/user-agent";

// [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE] On
// JavaScriptCore builds without WebKit 2bde8cfd8ecd an instance records its
// memory's size shortly before it registers on the memory. A grow by another
// thread in between is never recorded, so `memory.size` in the instance is
// too small and its optimized `memory.copy` and `memory.fill` trap on valid
// addresses, until the memory next grows.
//
// Threads of a process grow its memory at any time: the kernel Worker for
// their brk and mmap calls, and guest code with `memory.grow`, which nothing
// can hold back. So the race is not prevented here; it is detected, and the
// instance is replaced. The check uses what a grow does under the memory's
// lock, not timing: `memory.grow(0)` takes that lock and returns the true
// size. Sizes only increase, so an equal answer before and after an
// instantiation proves that the size the instance recorded in between is
// that same size, and the instance is registered by then, so every later
// grow updates it.
//
// WHY replace the instance rather than grow the memory by a page, which
// makes the engine correct it: a full memory cannot grow, and the page would
// be missing from what the program's own memory.grow can still get.
//
// Every engine but JavaScriptCore updates its instances correctly and only
// creates the instance.
//
// WHY TypeScript: this wraps `new WebAssembly.Instance`, which only the
// JavaScript host can call, around a JavaScript engine's defect.

/** Whether this engine's instances can miss a grow, so that creating one may be repeated. */
export const instancesCanMissGrows = isJavaScriptCoreRuntime(
  (globalThis as { navigator?: { userAgent?: string } }).navigator?.userAgent,
);

/** An unshared memory stays with one thread, and `memory.grow(0)` would detach its buffer. */
function otherThreadsCanGrow(memory: WebAssembly.Memory): boolean {
  return instancesCanMissGrows && memory.buffer instanceof SharedArrayBuffer;
}

/** The memory's size in pages, read under its lock. */
function livePages(memory: WebAssembly.Memory, ptrWidth: 4 | 8): number {
  return Number(memory.grow((ptrWidth === 8 ? 0n : 0) as number));
}

/**
 * Create an instance that imports process memory as its first memory, while
 * other threads of the process may grow that memory.
 *
 * `create` runs again for each attempt that a grow overlapped, so it must not
 * run program code: a start function belongs after this call. Each repeat
 * needs another grow and the memory has a maximum, so the loop ends.
 * A replaced instance is still registered on the memory, so it is retained
 * like any other until this Worker's drain
 * (JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN, `program/wasm-instance-retention.ts`).
 */
export function instantiateOnProcessMemory(
  memory: WebAssembly.Memory,
  ptrWidth: 4 | 8,
  create: () => WebAssembly.Instance,
): WebAssembly.Instance {
  if (!otherThreadsCanGrow(memory)) return create();
  let before = livePages(memory, ptrWidth);
  for (;;) {
    const instance = create();
    const after = livePages(memory, ptrWidth);
    if (after === before) return instance;
    noteProcessMemoryInstance(instance);
    before = after;
  }
}

/** `instantiateOnProcessMemory` for an asynchronous `create`. */
export async function instantiateOnProcessMemoryAsync(
  memory: WebAssembly.Memory,
  ptrWidth: 4 | 8,
  create: () => Promise<WebAssembly.Instance>,
): Promise<WebAssembly.Instance> {
  if (!otherThreadsCanGrow(memory)) return await create();
  let before = livePages(memory, ptrWidth);
  for (;;) {
    const instance = await create();
    const after = livePages(memory, ptrWidth);
    if (after === before) return instance;
    noteProcessMemoryInstance(instance);
    before = after;
  }
}
