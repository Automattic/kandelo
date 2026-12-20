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
 * destroyed only with its Worker, which the kernel terminates when no thread
 * of that process can grow the memory any more.
 *
 * Other engines leave retention disabled: their instances are collected as
 * soon as they are unreachable.
 *
 * @internal
 */
const retainedInstances = new Set<WebAssembly.Instance>();
let retaining = false;

/** Retain every later process-memory instance until this Worker ends. */
export function retainWasmInstancesUntilWorkerEnds(): void {
  retaining = true;
}

/** Record one instance that imports process memory. */
export function noteProcessMemoryInstance(instance: WebAssembly.Instance): void {
  if (retaining) retainedInstances.add(instance);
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

/** Bytes allocated per drain round to drive the collector. */
const DRAIN_ROUND_BYTES = 4 * 1024 * 1024;

/**
 * What a running drain must keep alive: its registry, whose callbacks stop
 * once the registry itself is collected, and the memories its instances
 * import. Locals are not enough: on JavaScriptCore, locals named after
 * the last `await` only in `void name;` statements did not keep the
 * registry alive, so its callbacks never ran and the drain waited forever.
 */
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
 * The wait has no time limit: an instance that stays reachable keeps the
 * Worker from draining, which is a leak to fix, not a reason to terminate it
 * while it can still crash the page. `onSlowRound` reports progress so such
 * a leak is visible.
 */
export async function drainRetainedInstances(
  keepAlive: readonly WebAssembly.Memory[],
  onSlowRound?: (round: number, remaining: number) => void,
): Promise<void> {
  let remaining = retainedInstances.size;
  if (remaining === 0) return;
  const registry = new FinalizationRegistry<number>(() => { remaining--; });
  drainRoots = { registry, keepAlive };
  for (const instance of retainedInstances) registry.register(instance, 0);
  retainedInstances.clear();
  retaining = false;
  // Allocation drives JavaScriptCore toward a full collection; old instances
  // are found dead only by a full one. Yield between rounds so the
  // registry's cleanup task can run.
  let garbage: ArrayBuffer[] = [];
  for (let round = 1; remaining > 0; round++) {
    for (let bytes = 0; bytes < DRAIN_ROUND_BYTES; bytes += 64 * 1024) garbage.push(new ArrayBuffer(64 * 1024));
    if (garbage.length > 1024) garbage = [];
    await yieldTask();
    // A drain normally ends within a few hundred rounds; 2048 rounds is
    // 8 GiB allocated, so an instance is still reachable.
    if (round % 2048 === 0) onSlowRound?.(round, remaining);
  }
  // The memories stay referenced until here, after every instance is gone.
  drainRoots = undefined;
}
