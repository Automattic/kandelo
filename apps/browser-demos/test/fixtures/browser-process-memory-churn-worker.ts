import { BrowserProcessMemoryFactory } from "../../../../host/src/kernel/browser/process-memory-factory";
import { PROGRAM_CONTROL } from "../../../../host/src/generated/abi";
import { ProcessMemories } from "../../../../host/src/kernel/process-memories";
import {
  CONSTRAINED_MEMORY_PROFILE,
  runtimeMemoryProfileSignals,
} from "../../../../host/src/shared/runtime-memory-profile";

// Churns short-lived constrained-profile process memories the way a build
// does, through the same allocator and factory the browser kernel uses.
// Each memory is shared with its own short-lived Worker, as a process's is,
// and that Worker is terminated before the memory is released. On an engine
// that charges declared ceilings, ballast first fills its reservation pool
// and then leaves about an iOS pool's worth (~6-8 GiB) free.

const LIFETIMES = 600;
const CONCURRENCY = 20;
const BALLAST_PAGES = 16384; // 1 GiB
const BALLAST_FREED = 7;

const PROCESS_SOURCE = `self.onmessage = (event) => {
  new Uint8Array(event.data.buffer)[0] = 1;
  self.postMessage(0);
};`;

function newBallast(): WebAssembly.Memory {
  return new WebAssembly.Memory({ initial: 1, maximum: BALLAST_PAGES, shared: true });
}

// Count constructions in this realm, which stands in for the kernel worker.
// With the disposable-realm factory, each one follows a refusal there.
let ownerRealmConstructions = 0;
const NativeMemory = WebAssembly.Memory;
(WebAssembly as { Memory: unknown }).Memory = new Proxy(NativeMemory, {
  construct(target, args) {
    if ((args[0] as { maximum?: number }).maximum !== BALLAST_PAGES) {
      ownerRealmConstructions += 1;
    }
    return Reflect.construct(target, args);
  },
});

self.onmessage = async () => {
  const chargesDeclaredCeilings = runtimeMemoryProfileSignals({
    userAgent: navigator.userAgent,
  }).chargesDeclaredCeilings;
  const factory = chargesDeclaredCeilings ? new BrowserProcessMemoryFactory() : undefined;
  let allocatorRefusals = 0; // refusals the owner-realm retry did not clear
  const { facts: FACT, effects: EFFECT } = PROGRAM_CONTROL;
  let nextId = 1;
  // Stands in for the kernel, which also waits before it tries again.
  const memories: ProcessMemories = new ProcessMemories({
    alive: true,
    nextId: () => nextId++,
    told: () => Promise.resolve(),
    tell({ kind, program }) {
      const make = () => memories.perform(EFFECT.makeMemory, program, 0);
      if (kind === FACT.memoryWanted) make();
      else if (kind === FACT.memoryRefused) setTimeout(make, 50);
    },
  }, {
    maxTotalBytes: 1024 * 1024 * 1024,
    createMemoryAsync: factory
      ? async (request) => {
        try {
          return await factory.allocate(request);
        } catch (error) {
          if (error instanceof RangeError) allocatorRefusals += 1;
          throw error;
        }
      }
      : undefined,
  });
  const ballast: WebAssembly.Memory[] = [];
  const processUrl = URL.createObjectURL(
    new Blob([PROCESS_SOURCE], { type: "application/javascript" }),
  );
  try {
    if (chargesDeclaredCeilings) {
      for (;;) {
        try {
          ballast.push(newBallast());
        } catch {
          break;
        }
        if (ballast.length > 512) throw new Error("reservation pool never filled");
      }
      ballast.length = Math.max(0, ballast.length - BALLAST_FREED);
    }
    let started = 0;
    let finished = 0;
    const failures: string[] = [];
    const startedAt = performance.now();
    const lane = async () => {
      while (started < LIFETIMES) {
        started += 1;
        try {
          const lease = await memories.fresh({
            ptrWidth: 4,
            initialPages: 1,
            maximumPages: CONSTRAINED_MEMORY_PROFILE.processMaxPages,
          });
          const process = new Worker(processUrl);
          try {
            await new Promise((resolve, reject) => {
              process.onmessage = resolve;
              process.onerror = (event) => reject(new Error(event.message));
              process.postMessage(lease.memory);
            });
          } finally {
            process.terminate();
          }
          lease.release();
          finished += 1;
        } catch (error) {
          failures.push(`${(error as Error)?.name}: ${(error as Error)?.message ?? error}`);
        }
      }
    };
    await Promise.all(Array.from({ length: CONCURRENCY }, lane));
    self.postMessage({
      chargesDeclaredCeilings,
      ballast: ballast.length,
      finished,
      failures: failures.slice(0, 5),
      failureCount: failures.length,
      allocatorRefusals,
      ownerRealmConstructions,
      lifetimesPerSecond: Math.round(finished / ((performance.now() - startedAt) / 1000)),
    });
  } catch (error) {
    self.postMessage({ error: String(error) });
  } finally {
    ballast.length = 0;
    URL.revokeObjectURL(processUrl);
    factory?.dispose();
  }
};
