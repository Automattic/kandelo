import { vi } from "vitest";

import { CH_TOTAL_SIZE, THREAD_SLOT_LAUNCH_RECORD_BYTES } from "../src/generated/abi";
import { modeledSlotChannel, playGuestsOf } from "./support/mock-channels";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,
} from "../src/kernel/entry-gate";
import { allocateKernelScratchRegion } from "../src/kernel/scratch";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";

interface KernelWorkerTestAuthority {
  initializeKernelForTest(options: {
    readonly instance: WebAssembly.Instance;
    readonly gate: KernelEntryGate;
    readonly mainScratch: ReturnType<typeof allocateKernelScratchRegion>;
  }): void;
}

interface KernelWorkerTestScratchOptions {
  readonly boundInstance?: WebAssembly.Instance;
  readonly gate?: KernelEntryGate;
  readonly kernelExports?: Readonly<Record<string, unknown>>;
  /** Restrict the genuine fixture to these exports for required-export tests. */
  readonly kernelExportNames?: readonly string[];
}

/** Stable initial image for synthetic fixtures which do not model exec. */
export function initialProcessExecGeneration(memory: WebAssembly.Memory) {
  return (_pid: number, pointer: number | bigint, capacity: number): number => {
    if (capacity !== 8) return -22;
    new DataView(memory.buffer).setBigUint64(Number(pointer), 0n, true);
    return 8;
  };
}

/** The memory of the program that a worker under test runs as `pid`. */
export function registeredMemory(worker: object, pid: number): WebAssembly.Memory {
  const { processes } = worker as { processes: Map<number, { memory: WebAssembly.Memory }> };
  const registration = processes.get(pid);
  if (!registration) throw new Error(`no process ${pid} is registered`);
  return registration.memory;
}

/**
 * A kernel that makes a thread for every `clone`, and checks nothing. Without
 * a request in it, the thread starts at routine 0 with argument 0.
 */
export function threadExports(kernelMemory: WebAssembly.Memory, nextTid: (pid: number) => number) {
  let lastSlot = 0;
  return {
    /** What `kernel_channel_request` does then (support/mock-channels.ts). */
    clone: vi.fn((pid: number, room: number | bigint) => {
      const slot = ++lastSlot, address = BigInt(modeledSlotChannel(slot) - 65_536);
      new BigUint64Array(kernelMemory.buffer, Number(room), THREAD_SLOT_LAUNCH_RECORD_BYTES / 8).set([
        // The slot has three pages, and the variables are behind it.
        BigInt(slot), address, address + 3n * 65_536n, 65_536n, BigInt(nextTid(pid)), 0n, 0n, 0n, 0n, 0n, 0n,
      ]);
    }),
    kernel_give_back_thread_slot: vi.fn((_pid: number, _slot: number, _surely: number) => 0),
  };
}

/**
 * Install the same gated, capacity-carrying main scratch contract that
 * worker.init() creates.
 *
 * Structural export mocks remain owned by the test. The worker receives only
 * a genuine Wasm instance, its exact gate-bound facade, and an
 * allocator-created region for that same generation.
 */
export function installKernelWorkerTestScratch(
  worker: {
    readonly testAuthority?: KernelWorkerTestAuthority;
  },
  memory: WebAssembly.Memory,
  pointer = 128,
  pointerWidth: 4 | 8 = 4,
  options: KernelWorkerTestScratchOptions = {},
): number {
  const authority = worker.testAuthority;
  if (authority === undefined) {
    throw new Error("worker is not a module-authorized kernel test double");
  }
  if ((options.boundInstance === undefined) !== (options.gate === undefined)) {
    throw new Error(
      "a bound test instance and its exact kernel entry gate must be provided together",
    );
  }
  if (
    options.boundInstance !== undefined &&
    options.kernelExports !== undefined
  ) {
    throw new Error(
      "kernelExports cannot replace exports on an already-bound test instance",
    );
  }
  const gate = options.gate ?? new KernelEntryGate();
  const gatedInstance = options.boundInstance ?? (() => {
    const defaultExecGeneration = initialProcessExecGeneration(memory);
    const rawInstance = createKernelScratchTestInstance(
      pointerWidth,
      memory,
      // WHY: scratch fixtures intentionally resolve mutable test doubles at
      // call time. Rebuilding this shallow view preserves that late binding
      // while still supplying the neutral implementation; capturing a
      // one-time spread would silently ignore later fault injection.
      () => ({
        kernel_get_process_exec_generation: defaultExecGeneration,
        ...options.kernelExports,
      }),
      () => pointerWidth === 8 ? BigInt(pointer) : pointer,
      4,
      options.kernelExportNames,
    );
    return createKernelEntryGatedInstance(
      rawInstance,
      gate,
    );
  })();
  const mainScratch = allocateKernelScratchRegion(
    memory,
    gatedInstance.exports.kernel_alloc_scratch as
      (size: number) => number | bigint,
    CH_TOTAL_SIZE,
    pointerWidth,
    "test kernel syscall scratch",
    gatedInstance,
  );
  playGuestsOf(worker);
  authority.initializeKernelForTest({
    instance: gatedInstance,
    gate,
    mainScratch,
  });
  return pointer;
}
