import { vi } from "vitest";

import { CH_TOTAL_SIZE, ERRNO } from "../src/generated/abi";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,
} from "../src/kernel-entry-gate";
import { allocateKernelScratchRegion } from "../src/kernel-scratch";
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

/** Neutral Rust-owned timer teardown result for tests without platform timers. */
export function emptyProcessTimerCleanup(
  memory: WebAssembly.Memory,
): (_pid: number, outPointer: number | bigint, outCapacity: number) => number {
  return (_pid, outPointer, outCapacity) => {
    if (outCapacity < 12 || (outCapacity - 8) % 4 !== 0) return -22;
    const output = new DataView(memory.buffer);
    output.setUint32(Number(outPointer), 0, true);
    output.setUint32(Number(outPointer) + 4, 0, true);
    return 0;
  };
}

/** A kernel that always has room for one more thread. */
export function threadSlotExports(memory: WebAssembly.Memory) {
  let last = 0;
  return {
    kernel_take_thread_slot: vi.fn((_pid: number, _slotFor: number, out: number | bigint, _length: number) => {
      const id = ++last;
      const address = BigInt((60 + 4 * id) * 65_536);
      new BigUint64Array(memory.buffer, Number(out), 5).set([BigInt(id), address, 4n * 65_536n, address, 65_536n]);
      return 0;
    }),
    kernel_give_back_thread_slot: vi.fn((_pid: number, _slot: number) => 0),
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
    // Most worker tests do not model platform timers. An empty, bounded
    // Rust-owned cleanup record is the neutral production result; timer
    // ownership tests override this implementation explicitly.
    const defaultTimerCleanup = emptyProcessTimerCleanup(memory);
    const defaultThreadSlots = threadSlotExports(memory);
    const defaultExecGeneration = initialProcessExecGeneration(memory);
    const rawInstance = createKernelScratchTestInstance(
      pointerWidth,
      memory,
      // WHY: scratch fixtures intentionally resolve mutable test doubles at
      // call time. Rebuilding this shallow view preserves that late binding
      // while still supplying the neutral timer implementation; capturing a
      // one-time spread would silently ignore later fault injection.
      () => ({
        kernel_take_process_timer_cleanup: defaultTimerCleanup,
        ...defaultThreadSlots,
        kernel_get_process_exec_generation: defaultExecGeneration,
        kernel_fork_launch_errno: (busy: number, startup: number) =>
          busy || startup ? ERRNO.EAGAIN : ERRNO.ENOMEM,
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
  authority.initializeKernelForTest({
    instance: gatedInstance,
    gate,
    mainScratch,
  });
  return pointer;
}
