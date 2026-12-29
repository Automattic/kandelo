import { describe, expect, it, vi } from "vitest";

import {
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,

} from "../src/kernel-entry-gate";
import {
  allocateKernelScratchRegion,
  KernelScratchError,
} from "../src/kernel-scratch";
import {
} from "../src/generated/abi";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";
import { retryKernelEntryResult } from "../src/kernel-entry-retry";

const SCRATCH_OFFSET = 4096;
const SCRATCH_CAPACITY = 65_536;

interface RootHarness {
  readonly worker: ReturnType<typeof createCentralizedKernelWorkerTestDouble>;
  readonly gate: KernelEntryGate;
  readonly kernelBytes: Uint8Array;
  readonly implementations: Record<string, unknown>;
}

function kernelPointer(pointerWidth: 4 | 8, value: number): number | bigint {
  return pointerWidth === 8 ? BigInt(value) : value;
}

function makeRootHarness(pointerWidth: 4 | 8): RootHarness {
  const memory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
  const kernelBytes = new Uint8Array(memory.buffer);
  const implementations: Record<string, unknown> = {
    kernel_pty_master_read: () => 0,
    kernel_get_parent_pid: () => 0,
    kernel_reap_exited_child: () => 0,
  };
  const gate = new KernelEntryGate();
  const rawInstance = createKernelScratchTestInstance(
    pointerWidth,
    memory,
    () => implementations,
    () => kernelPointer(pointerWidth, SCRATCH_OFFSET),
    4,
    [
      "kernel_pty_master_read",
      "kernel_get_parent_pid",
      "kernel_reap_exited_child",
    ],
  );
  const instance = createKernelEntryGatedInstance(rawInstance, gate);
  const scratch = allocateKernelScratchRegion(
    memory,
    instance.exports.kernel_alloc_scratch as
      (capacity: number) => number | bigint,
    SCRATCH_CAPACITY,
    pointerWidth,
    "public entry-root test scratch",
    instance,
  );
  const worker = createCentralizedKernelWorkerTestDouble();
  worker.testAuthority.initializeKernelForTest({
    instance,
    gate,
    mainScratch: scratch,
    tcpScratch: scratch,
  });
  return { worker, gate, kernelBytes, implementations };
}

describe("CentralizedKernelWorker public kernel-entry roots", () => {
  it.each([4, 8] as const)("does not queue a rejected wasm%s host reap before its later-turn retry", async pointerWidth => {
    const harness = makeRootHarness(pointerWidth), scheduled: Array<() => void> = [];
    const parent = vi.fn(() => 0), reap = vi.fn(() => 0);
    harness.implementations.kernel_get_parent_pid = parent;
    harness.implementations.kernel_reap_exited_child = reap;
    let result!: Promise<unknown>;
    harness.gate.invokeKernelExport("active outer export", () => {
      result = retryKernelEntryResult(() => harness.worker.reapHostOwnedExitedProcess(41),
        retry => scheduled.push(retry));
      expect(parent).not.toHaveBeenCalled();
      return 0;
    });
    await Promise.resolve();
    // Refused result-bearing ingress must retain no callback. Draining the
    // enclosing entry cannot consume the child's status behind its caller.
    expect(parent).not.toHaveBeenCalled(); expect(reap).not.toHaveBeenCalled();
    expect(scheduled).toHaveLength(1);
    scheduled.shift()!();
    await expect(result).resolves.toBe("reaped");
    expect(parent).toHaveBeenCalledExactlyOnceWith(41);
    expect(reap).toHaveBeenCalledExactlyOnceWith(0, 41);
  });
  it.each([4, 8] as const)("passes on what is written to the terminal of a process (wasm%s)", async (pointerWidth) => {
    const harness = makeRootHarness(pointerWidth);
    const written = [Uint8Array.of(1, 2, 3), new Uint8Array(4096).fill(7)];
    const read = vi.fn((_pid: number, pointer: number | bigint, capacity: number) => {
      const next = written.shift();
      if (next === undefined) return 0;
      expect(capacity).toBe(4096);
      harness.kernelBytes.set(next, Number(pointer));
      return next.byteLength;
    });
    harness.implementations.kernel_pty_master_read = read;
    const heard: Uint8Array[] = [];
    harness.worker.onPtyOutput(41, (data) => heard.push(data));
    // Each read asks for the next one after the kernel has returned.
    await vi.waitFor(() => expect(heard).toEqual([Uint8Array.of(1, 2, 3), new Uint8Array(4096).fill(7)]));
    expect(read.mock.calls.every(([pid]) => pid === 41)).toBe(true);
  });

  it("does not take more output than there is room for", () => {
    const harness = makeRootHarness(4);
    harness.implementations.kernel_pty_master_read = (_pid: number, _pointer: number, capacity: number) => capacity + 1;
    let failure: unknown;
    try {
      harness.worker.onPtyOutput(41, () => {});
    } catch (error) {
      failure = error;
    }
    expect((failure as Error & { cause?: unknown }).cause).toBeInstanceOf(KernelScratchError);
  });
});
