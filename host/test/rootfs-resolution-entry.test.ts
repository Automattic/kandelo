import { afterEach, describe, expect, it, vi } from "vitest";

import { createCentralizedKernelWorkerTestDouble } from "../src/kernel-worker";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,
} from "../src/kernel-entry-gate";
import { allocateKernelScratchRegion } from "../src/kernel-scratch";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";

/**
 * A transfer hands resolved bytes to the kernel on its own schedule, between
 * syscalls, audio frames and timers. Each call must be ordinary kernel
 * ingress: a direct export call made while other ingress is queued is refused
 * by the entry gate, which failed transfers (and so reads, as EIO) whenever
 * audio was playing.
 */

const SCRATCH_OFFSET = 4096;

function resolutionHarness() {
  const memory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
  const order: string[] = [];
  const implementations: Record<string, unknown> = {
    kernel_resolve_data: (request: number, pointer: number, length: number) => {
      const bytes = new Uint8Array(memory.buffer, pointer, length);
      order.push(`data ${request} ${[...bytes].join(",")}`);
      return request === 9 ? -2 : 0; // ENOENT: a request the kernel ended
    },
    kernel_resolve_restart: (request: number) => { order.push(`restart ${request}`); return 0; },
    kernel_resolve_end: (request: number, status: number) => { order.push(`end ${request} ${status}`); return 0; },
  };
  const gate = new KernelEntryGate();
  const instance = createKernelEntryGatedInstance(
    createKernelScratchTestInstance(
      4,
      memory,
      () => implementations,
      () => SCRATCH_OFFSET,
      4,
      ["kernel_resolve_data", "kernel_resolve_restart", "kernel_resolve_end"],
    ),
    gate,
  );
  const scratch = allocateKernelScratchRegion(
    memory,
    instance.exports.kernel_alloc_scratch as (capacity: number) => number,
    65_608,
    4,
    "resolution entry test scratch",
    instance,
  );
  // The Worker's own task queue, run by the test.
  const tasks: Array<() => void> = [];
  vi.stubGlobal("setImmediate", (task: () => void) => { tasks.push(task); return tasks.length; });
  const worker = createCentralizedKernelWorkerTestDouble();
  vi.unstubAllGlobals();
  worker.testAuthority.initializeKernelForTest({ instance, gate, mainScratch: scratch, tcpScratch: scratch });
  /** Queue an unrelated ingress (an audio frame, say) behind an active entry. */
  const queueOtherIngress = (label: string) => {
    gate.invokeKernelExport("active outer export", () => {
      gate.runOrDeferVoidIngress(label, () => { order.push(label); return undefined; });
      return 0;
    });
  };
  return { worker, order, tasks, queueOtherIngress };
}

afterEach(() => vi.unstubAllGlobals());

describe("deferred resolution kernel entries", () => {
  it("run on a later task, in order behind ingress already queued", async () => {
    const { worker, order, tasks, queueOtherIngress } = resolutionHarness();
    const kernel = worker.rootfsResolutionKernel();
    const data = kernel.resolveData(3, new Uint8Array([7, 8, 9]));
    const restart = kernel.resolveRestart(3);
    const end = kernel.resolveEnd(3, 0);
    expect(order, "nothing enters the kernel on the caller's task").toEqual([]);
    expect(tasks).toHaveLength(3);

    // Each call's task runs while another ingress is still queued.
    for (const label of ["audio 1", "audio 2", "audio 3"]) {
      queueOtherIngress(label);
      tasks.shift()!();
      await Promise.resolve();
    }

    await expect(data).resolves.toBe(0);
    await expect(restart).resolves.toBe(0);
    await expect(end).resolves.toBe(0);
    expect(order).toEqual([
      "audio 1", "data 3 7,8,9",
      "audio 2", "restart 3",
      "audio 3", "end 3 0",
    ]);
  });

  it("settles with the kernel's refusal", async () => {
    const { worker, tasks } = resolutionHarness();
    const data = worker.rootfsResolutionKernel().resolveData(9, new Uint8Array([1]));
    tasks.shift()!();
    await expect(data).resolves.toBe(-2);
  });
});
