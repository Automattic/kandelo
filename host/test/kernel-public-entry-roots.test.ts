import { describe, expect, it, vi } from "vitest";

import {
  createKernelDriverTestDouble,
} from "../src/kernel/driver";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,

} from "../src/kernel/entry-gate";
import {
  allocateKernelScratchRegion,
  KernelScratchError,
} from "../src/kernel/scratch";
import { SETTLED } from "../src/generated/abi";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";
import { retryKernelEntryResult } from "../src/kernel/entry-retry";

const SCRATCH_OFFSET = 4096;
const SCRATCH_CAPACITY = 65_536;

interface RootHarness {
  readonly worker: ReturnType<typeof createKernelDriverTestDouble>;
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
    kernel_settle: () => 0,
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
      "kernel_settle",
      "kernel_reap_job",
      "kernel_drain_wait_completions",
      "kernel_wait_next_timeout_ns",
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
  const worker = createKernelDriverTestDouble();
  worker.testAuthority.initializeKernelForTest({
    instance,
    gate,
    mainScratch: scratch,
    tcpScratch: scratch,
  });
  return { worker, gate, kernelBytes, implementations };
}

describe("KernelDriver public kernel-entry roots", () => {
  it.each([4, 8] as const)("does not queue a refused wasm%s reap of a job, which its caller repeats", async pointerWidth => {
    const harness = makeRootHarness(pointerWidth), scheduled: Array<() => void> = [];
    const reap = vi.fn((at: number | bigint, bytes: number) => {
      expect([...new Uint32Array(harness.kernelBytes.slice(Number(at), Number(at) + bytes).buffer)]).toEqual([41, 43]);
      return 0;
    });
    harness.implementations.kernel_reap_job = reap;
    let result!: Promise<unknown>;
    harness.gate.invokeKernelExport("active outer export", () => {
      result = retryKernelEntryResult(() => harness.worker.reapOwnedJobExitedProcesses(new Set([41, 43])),
        retry => scheduled.push(retry));
      return 0;
    });
    await Promise.resolve();
    expect(reap).not.toHaveBeenCalled();
    expect(scheduled).toHaveLength(1);
    scheduled.shift()!();
    await result;
    expect(reap).toHaveBeenCalledOnce();
    // -EBUSY: one of them still runs.
    harness.implementations.kernel_reap_job = () => -16;
    expect(() => harness.worker.reapOwnedJobExitedProcesses(new Set([41]))).toThrow("Cannot reap the processes 41 of a job: errno 16");
  });
  it("asks for the next deadline once for each that has passed, after it has settled", () => {
    vi.useFakeTimers();
    try {
      const harness = makeRootHarness(4), calls: string[] = [];
      // An expired timerfd: the kernel wants another look at once until it has settled.
      let expired = false, left = 0;
      harness.implementations.kernel_drain_wait_completions = () => { calls.push("collect"); return 0; };
      harness.implementations.kernel_settle = () => {
        calls.push("settle");
        expired = false;
        const work = left;
        left = 0;
        return work;
      };
      harness.implementations.kernel_wait_next_timeout_ns = () => { calls.push("deadline"); return expired ? 0n : 2_000_000n; };
      left = SETTLED.completions;
      harness.worker.testAuthority.settleForTest();
      expect(vi.getTimerCount()).toBe(1);
      calls.length = 0;
      expired = true;
      vi.advanceTimersByTime(2);
      expect(calls).toEqual(["collect", "settle", "deadline"]);
      expect(vi.getTimerCount(), "one timer for the next deadline").toBe(1);
      vi.advanceTimersByTime(1);
      expect(calls, "and none before it").toHaveLength(3);
    } finally {
      vi.useRealTimers();
    }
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
