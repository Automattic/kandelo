import { keepReachable } from "./keep-reachable";

/**
 * Keep process-memory Wasm instances alive for the life of their Worker.
 *
 * [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
 * JavaScriptCore crashes the web content process when one thread grows a
 * shared `WebAssembly.Memory` by at least one page while another thread
 * destroys an instance that imports it, whether the garbage collector frees
 * the instance or its Worker is closed or terminated. A standalone
 * reproduction is in tests/runtime-workarounds/<ID>/. On JavaScriptCore the
 * browser worker entry enables retention, so an instance bound to process
 * memory (the thread's main instance, or a side module after dlclose) is
 * destroyed only after its Worker's drain has seen it collected (see
 * `drainRetainedInstances`), and the Worker ends only after that.
 * Every instance a process Worker creates on a shared memory is recorded
 * here, so that a Worker can end as soon as its drain finishes.
 *
 * Other engines leave retention disabled: their instances are collected as
 * soon as they are unreachable.
 *
 * @internal
 */
const retainedInstances = new Set<WebAssembly.Instance>();
/** Kernel memory objects those instances import; see `noteKernelMemoryInstance`. */
const retainedKernelMemories = new Set<WebAssembly.Memory>();
/** Drops a cache's hold on a retained instance; see `noteProcessMemoryInstance`. */
const cacheReleases = new Set<() => void>();
let retaining = false;

/** Retain every later process-memory instance until this Worker ends. */
export function retainWasmInstancesUntilWorkerEnds(): void {
  retaining = true;
}

/**
 * Record one instance that imports process memory.
 *
 * A cache that keeps the instance keyed by its memory (a `WeakMap`) passes
 * `forget`, which removes the entry: the drain keeps that memory alive, so
 * the cache would otherwise keep the instance reachable and the drain would
 * never finish.
 */
export function noteProcessMemoryInstance(instance: WebAssembly.Instance, forget?: () => void): void {
  if (!retaining) return;
  retainedInstances.add(instance);
  if (forget) cacheReleases.add(forget);
}

/**
 * Record one in-thread kernel instance, or its guest-memory bridge: both
 * import the kernel memory, which the kernel grows for as long as the
 * computer runs. Retention keeps the garbage collector from destroying one
 * (an unused prepared instance, or one whose attach was refused) while
 * another thread grows that memory. The instance is still destroyed when its
 * Worker ends, and the kernel memory may grow then; see the workaround entry.
 *
 * `memory` is the exact kernel memory object the instance imports. A Worker
 * receives the kernel memory once when it prepares as a spare and again with
 * its launch, and each delivery makes its own object. The drain must keep
 * the imported one alive; another object for the same memory does not count.
 */
export function noteKernelMemoryInstance(instance: WebAssembly.Instance, memory: WebAssembly.Memory): void {
  if (!retaining) return;
  retainedInstances.add(instance);
  retainedKernelMemories.add(memory);
}

/** A task boundary without setTimeout's nesting clamp (4 ms on WebKit). */
function yieldTask(): Promise<void> {
  return new Promise((resolve) => {
    const channel = new MessageChannel();
    channel.port1.onmessage = () => { channel.port1.close(); resolve(); };
    channel.port2.postMessage(0);
  });
}

/** Clones of each kept memory's buffer in a drain's first turn, and at most. */
const DRAIN_CLONES_FIRST = 4;
const DRAIN_CLONES_MAX = 64;

/**
 * Turns without a collected instance after which a drain slows to one turn
 * per `STALLED_DRAIN_TURN_MS`. A drain normally ends within five turns; an
 * instance still reachable after this many is a leak, and the drain must
 * not keep a CPU busy for the rest of the Worker's life.
 */
const DRAIN_TURNS_WITHOUT_PROGRESS = 1024;
const STALLED_DRAIN_TURN_MS = 1000;

/** How long a drain waits between reports that it has not finished. */
const SLOW_DRAIN_REPORT_MS = 30_000;

/** Keeps a running drain's registry reachable; see `drainRetainedInstances`. */
const DRAIN_SLOT = "wasm-instance-drain";

/**
 * End this Worker's retention so it can be terminated without the crash.
 *
 * [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] The crash
 * needs a Worker's VM to be destroyed while one of its instances is still
 * registered on a shared memory another thread grows: VM teardown can
 * destroy the instance's `WebAssembly.Memory` object before the instance,
 * and the grow then reads it. So before the Worker ends, every retained
 * instance is released and collected while the VM still runs and while each
 * memory object is kept alive (`keepAlive`, and every kernel memory object
 * recorded with its instance): an instance's destructor unregisters it
 * from its memories, and a `FinalizationRegistry` callback for an instance
 * runs only after that destructor. The returned promise resolves once every
 * instance has been reported; the caller then lets the Worker be terminated.
 *
 * Old instances die only in a full collection. To get one promptly, each
 * turn clones the buffer of every kept memory. JavaScriptCore charges each
 * new wrapper of a shared buffer with the buffer's whole length, so a few
 * clones take the Worker past its collection budget; the eden collection
 * that follows does not subtract dead buffers, so the next one is full. No
 * memory is allocated: a clone wraps the same bytes. (Allocating real
 * garbage instead costs in proportion to the Worker's memory, up to 3 GiB
 * per thread of a large program, and many threads ending together took the
 * page past WebKit's memory limit; waiting for the collector's own timers
 * took up to 46 s.) Should the engine's accounting change, the drain gets
 * slower, not unsafe: the guarantee is the registry's report.
 *
 * The wait has no time limit: an instance that stays reachable keeps the
 * Worker from ending, which is a leak to fix, not a reason to terminate it
 * while it can still crash the page. `onSlowDrain` reports such a wait
 * every `SLOW_DRAIN_REPORT_MS`.
 */
export async function drainRetainedInstances(
  keepAlive: readonly WebAssembly.Memory[],
  onSlowDrain?: (waitedMs: number, remaining: number) => void,
): Promise<void> {
  for (const forget of cacheReleases) forget();
  cacheReleases.clear();
  let remaining = retainedInstances.size;
  if (remaining === 0) return;
  const registry = new FinalizationRegistry<number>(() => { remaining--; });
  // WHY: nothing below reads the registry again, and one that is itself
  // collected reports nothing: the drain would never end, and its Worker
  // would hold the process's memory for the life of the computer.
  keepReachable(DRAIN_SLOT, registry);
  // Every turn uses each of these, which keeps them alive until the last
  // instance is gone.
  const memories = [...keepAlive, ...retainedKernelMemories];
  for (const instance of retainedInstances) registry.register(instance, 0);
  retainedInstances.clear();
  retaining = false;
  const started = Date.now();
  let nextReport = SLOW_DRAIN_REPORT_MS;
  let clones = DRAIN_CLONES_FIRST;
  let seen = remaining;
  let turnsWithoutProgress = 0;
  while (remaining > 0) {
    for (let i = 0; i < clones; i++) for (const memory of memories) structuredClone(memory.buffer);
    if (turnsWithoutProgress < DRAIN_TURNS_WITHOUT_PROGRESS) await yieldTask();
    else await new Promise<void>((resolve) => setTimeout(resolve, STALLED_DRAIN_TURN_MS));
    if (remaining < seen) {
      seen = remaining;
      turnsWithoutProgress = 0;
    } else {
      turnsWithoutProgress++;
      clones = Math.min(clones * 2, DRAIN_CLONES_MAX);
    }
    const waited = Date.now() - started;
    if (waited >= nextReport) {
      onSlowDrain?.(waited, remaining);
      nextReport += SLOW_DRAIN_REPORT_MS;
    }
  }
  keepReachable(DRAIN_SLOT, undefined);
  retainedKernelMemories.clear();
}
