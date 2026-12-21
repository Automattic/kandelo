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
 * machine runs. Retention keeps the garbage collector from destroying one
 * (an unused prepared instance, or one whose attach was refused) while
 * another thread grows that memory. The instance is still destroyed when its
 * Worker ends, and the kernel memory may grow then; see the workaround entry.
 */
export function noteKernelMemoryInstance(instance: WebAssembly.Instance): void {
  if (retaining) retainedInstances.add(instance);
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

let drainRoots: { registry: FinalizationRegistry<number>; keepAlive: readonly WebAssembly.Memory[] } | undefined;

/**
 * End this Worker's retention so it can be terminated without the crash.
 *
 * [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] The crash
 * needs a Worker's VM to be destroyed while one of its instances is still
 * registered on a shared memory another thread grows: VM teardown can
 * destroy the instance's `WebAssembly.Memory` object before the instance,
 * and the grow then reads it. So before the Worker ends, every retained
 * instance is released and collected while the VM still runs and while each
 * memory object is kept alive (`keepAlive`, every shared memory the
 * instances import): an instance's destructor unregisters it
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
  drainRoots = { registry, keepAlive };
  for (const instance of retainedInstances) registry.register(instance, 0);
  retainedInstances.clear();
  retaining = false;
  const started = Date.now();
  let nextReport = SLOW_DRAIN_REPORT_MS;
  let clones = DRAIN_CLONES_FIRST;
  let seen = remaining;
  let turnsWithoutProgress = 0;
  while (remaining > 0) {
    for (let i = 0; i < clones; i++) for (const memory of keepAlive) structuredClone(memory.buffer);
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
  // The memories stay referenced until here, after every instance is gone.
  drainRoots = undefined;
}

/** The `WebAssembly.Memory` objects in a relayed message, a few levels deep. */
function memoriesIn(value: unknown, found: WebAssembly.Memory[] = [], depth = 0): WebAssembly.Memory[] {
  if (value === null || typeof value !== "object" || depth > 4) return found;
  if (value instanceof WebAssembly.Memory) {
    found.push(value);
    return found;
  }
  if (ArrayBuffer.isView(value) || value instanceof ArrayBuffer
    || (typeof SharedArrayBuffer !== "undefined" && value instanceof SharedArrayBuffer)
    || value instanceof WebAssembly.Module) return found;
  for (const item of Array.isArray(value) ? value : Object.values(value)) memoriesIn(item, found, depth + 1);
  return found;
}

/**
 * Have the shared memories a realm only relays collected there promptly.
 *
 * JavaScriptCore reserves a shared `WebAssembly.Memory`'s whole maximum when
 * it is constructed (1 GiB for a process memory) and releases the
 * reservation only once every object of that memory, in every realm, is
 * collected. The Worker supervisor receives each process memory only to pass
 * it on in a Worker's init, and it allocates so little that it rarely
 * collects: the memories of processes long ended stayed reserved there until
 * no new process memory could be constructed (`fork: Out of memory` while a
 * WordPress machine started). After each relay this clones the buffer of a
 * memory the realm keeps anyway (`useMemory`, the kernel memory), as the drain
 * does, until a `FinalizationRegistry` reports every relayed object
 * collected. The relayed objects are never held: the registry and the clones
 * of another memory's buffer are the only references this keeps. With no
 * memory to clone it leaves collection to the engine.
 */
export class RelayedMemoryCollector {
  #pending = 0;
  #running = false;
  readonly #registry = new FinalizationRegistry<undefined>(() => { this.#pending--; });
  #memory: WebAssembly.Memory | undefined;

  /** The memory whose buffer is cloned: one this realm keeps for its own use. */
  useMemory(memory: WebAssembly.Memory): void {
    this.#memory = memory;
  }

  /** Relayed objects not yet reported collected. */
  get pending(): number {
    return this.#pending;
  }

  /** Call after relaying `message`, once this realm no longer uses it. */
  relayed(message: unknown): void {
    const memories = memoriesIn(message);
    if (memories.length === 0) return;
    for (const memory of memories) {
      this.#registry.register(memory, undefined);
      this.#pending++;
    }
    if (!this.#running) void this.#collect();
  }

  async #collect(): Promise<void> {
    this.#running = true;
    try {
      let clones = DRAIN_CLONES_FIRST;
      let seen = this.#pending;
      let turnsWithoutProgress = 0;
      while (this.#pending > 0) {
        const memory = this.#memory;
        if (memory === undefined) return;
        for (let i = 0; i < clones; i++) structuredClone(memory.buffer);
        if (turnsWithoutProgress < DRAIN_TURNS_WITHOUT_PROGRESS) await yieldTask();
        else await new Promise<void>((resolve) => setTimeout(resolve, STALLED_DRAIN_TURN_MS));
        if (this.#pending < seen) {
          turnsWithoutProgress = 0;
          clones = DRAIN_CLONES_FIRST;
        } else {
          turnsWithoutProgress++;
          clones = Math.min(clones * 2, DRAIN_CLONES_MAX);
        }
        // Later relays add to the count; progress is measured from here.
        seen = this.#pending;
      }
    } finally {
      this.#running = false;
    }
  }
}
