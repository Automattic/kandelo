import { describe, expect, it } from "vitest";
import { createCentralizedKernelWorkerTestDouble } from "../src/kernel-worker";
import { createKernelEntryGatedInstance, KernelEntryGate } from "../src/kernel-entry-gate";
import { allocateKernelScratchRegion } from "../src/kernel-scratch";
import { CH_TOTAL_SIZE } from "../src/generated/abi";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";

const DOORBELL = 64;

/** A kernel Worker that listens for the bell, and what each drain does. */
function listening(drains: ((gate: KernelEntryGate) => void)[]) {
  const memory = new WebAssembly.Memory({ initial: 4, maximum: 4, shared: true });
  const words = new Int32Array(memory.buffer);
  const ring = () => {
    Atomics.add(words, DOORBELL / 4, 1);
    Atomics.notify(words, DOORBELL / 4);
  };
  const gate = new KernelEntryGate();
  let drained = 0;
  let finish!: () => void;
  const finished = new Promise<void>((resolve) => { finish = resolve; });
  const instance = createKernelEntryGatedInstance(createKernelScratchTestInstance(
    8, memory,
    () => ({
      // A drain begins with this call.
      kernel_settle_wakeup_events: () => {
        drains[drained++]?.(gate);
        if (drained === drains.length) finish();
        return 0;
      },
      kernel_drain_wakeup_events: () => 0,
    }),
    () => 4_096n, 4, ["kernel_settle_wakeup_events", "kernel_drain_wakeup_events"],
  ), gate);
  const scratch = allocateKernelScratchRegion(
    memory, instance.exports.kernel_alloc_scratch as (capacity: number) => bigint,
    CH_TOTAL_SIZE, 8, "doorbell test scratch", instance,
  );
  const worker = createCentralizedKernelWorkerTestDouble({}) as unknown as Record<string, any>;
  worker.testAuthority.initializeKernelForTest({ instance, gate, mainScratch: scratch });
  worker.testAuthority.armDirectDoorbellForTest(DOORBELL);
  return { ring, finished };
}

// A program rings, then sleeps until the kernel Worker has acted. Each test
// here waits for ever if a ring is not heard.
describe("the bell of direct system calls", () => {
  it("is heard when it rings during a drain", async () => {
    const bell = listening([() => bell.ring(), () => {}]);
    bell.ring();
    await bell.finished;
  }, 5_000);

  it("is heard when the drain has to wait for its turn", async () => {
    let waited = false;
    const bell = listening([
      (gate) => {
        bell.ring();
        // Runs before the Worker hears that ring, and keeps the kernel busy
        // until after it.
        queueMicrotask(() => gate.runOrDeferVoidIngress("other work", (_scope, effects) => {
          effects.deferProtocolTransactionStart(() => { waited = true; });
        }));
      },
      () => { expect(waited).toBe(true); bell.ring(); },
      () => {},
    ]);
    bell.ring();
    await bell.finished;
  }, 5_000);
});
