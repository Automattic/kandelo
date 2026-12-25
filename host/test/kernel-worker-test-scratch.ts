import { vi } from "vitest";

import { CH_ARG_SIZE, CH_ARGS, CH_DATA, CH_TOTAL_SIZE, ERRNO } from "../src/generated/abi";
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

/** The memory of the program that a worker under test runs as `pid`. */
export function registeredMemory(worker: object, pid: number): WebAssembly.Memory {
  const { processes } = worker as { processes: Map<number, { memory: WebAssembly.Memory }> };
  const registration = processes.get(pid);
  if (!registration) throw new Error(`no process ${pid} is registered`);
  return registration.memory;
}

type ExitThread = (pid: number, tid: number, clearChildTid: number) => number | bigint;

/**
 * A kernel that makes every thread it is asked for. It takes the request out
 * of the caller's channel as crates/runtime-core/src/thread_create.rs does,
 * but checks nothing. `exitThread` stands for the removal of the thread.
 */
export function threadExports(
  kernelMemory: WebAssembly.Memory,
  guestMemory: (pid: number) => WebAssembly.Memory,
  nextTid: (pid: number) => number,
  exitThread: ExitThread = () => 0,
) {
  const threads = new Map<number, { slot: number; parentTid: number }>();
  let lastSlot = 0;
  const kernel_give_back_thread_slot = vi.fn((_pid: number, _slot: number) => 0);
  return {
    kernel_thread_create: vi.fn((
      pid: number, _caller: number, channel: bigint, out: number | bigint, _length: number,
    ) => {
      const request = new DataView(guestMemory(pid).buffer, Number(channel));
      const argument = (index: number) => request.getBigUint64(CH_ARGS + index * CH_ARG_SIZE, true) & 0xffff_ffffn;
      const flags = Number(argument(0));
      const tid = nextTid(pid);
      const slot = ++lastSlot;
      const address = BigInt((60 + 4 * slot) * 65_536);
      const parentTid = flags & 0x0010_0000 ? argument(2) : 0n;
      if (parentTid) new DataView(guestMemory(pid).buffer).setInt32(Number(parentTid), tid, true);
      threads.set(tid, { slot, parentTid: Number(parentTid) });
      new BigUint64Array(kernelMemory.buffer, Number(out), 12).set([
        BigInt(slot), address, 4n * 65_536n, address, 65_536n,
        BigInt(tid), BigInt(request.getUint32(CH_DATA, true)), BigInt(request.getUint32(CH_DATA + 4, true)),
        argument(1), argument(3), flags & 0x0020_0000 ? argument(4) : 0n, parentTid,
      ]);
      return 0;
    }),
    kernel_thread_launch_failed: vi.fn((pid: number, tid: number, slotInUse: number) => {
      const thread = threads.get(tid);
      threads.delete(tid);
      const status = Number(exitThread(pid, tid, 0));
      if (status < 0) return status;
      if (thread?.parentTid) {
        Atomics.compareExchange(new Int32Array(guestMemory(pid).buffer), thread.parentTid / 4, tid, 0);
      }
      if (thread && !slotInUse) kernel_give_back_thread_slot(pid, thread.slot);
      return 0;
    }),
    kernel_give_back_thread_slot,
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
