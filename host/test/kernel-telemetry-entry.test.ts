import { afterEach, describe, expect, it, vi } from "vitest";

import {
  createCentralizedKernelWorkerTestDouble,
  type CentralizedKernelWorker,
} from "../src/kernel-worker";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,
  KernelReentrantEntryError,
} from "../src/kernel-entry-gate";
import { allocateKernelScratchRegion } from "../src/kernel-scratch";
import { CH_TOTAL_SIZE } from "../src/generated/abi";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";

const TELEMETRY_EXPORT_NAMES = [
  "kernel_get_process_exit_status",
  "kernel_kgpu_state",
] as const;

interface TelemetryHarness {
  readonly worker: CentralizedKernelWorker;
  readonly gate: KernelEntryGate;
  readonly gatedInstance: WebAssembly.Instance;
  readonly implementations: Record<string, unknown>;
}

function kernelPointer(
  pointerWidth: 4 | 8,
  value: number,
): number | bigint {
  return pointerWidth === 8 ? BigInt(value) : value;
}

function makeHarness(
  pointerWidth: 4 | 8,
  options: {
    readonly gate?: KernelEntryGate;
    readonly exportNames?: readonly string[];
    readonly implementations?: Record<string, unknown>;
  } = {},
): TelemetryHarness {
  const gate = options.gate ?? new KernelEntryGate();
  const implementations: Record<string, unknown> = {
    kernel_get_process_exit_status: () => 0,
    kernel_kgpu_state: () => 0,
    ...options.implementations,
  };
  const memory = new WebAssembly.Memory({
    initial: 4,
    maximum: 4,
  });
  const rawInstance = createKernelScratchTestInstance(
    pointerWidth,
    memory,
    () => implementations,
    () => kernelPointer(pointerWidth, 4_096),
    4,
    options.exportNames ?? TELEMETRY_EXPORT_NAMES,
  );
  const gatedInstance = createKernelEntryGatedInstance(rawInstance, gate);
  const mainScratch = allocateKernelScratchRegion(
    memory,
    gatedInstance.exports.kernel_alloc_scratch as
      (capacity: number) => number | bigint,
    CH_TOTAL_SIZE,
    pointerWidth,
    "telemetry entry test scratch",
    gatedInstance,
  );
  const worker = createCentralizedKernelWorkerTestDouble();
  worker.testAuthority.initializeKernelForTest({
    instance: gatedInstance,
    gate,
    mainScratch,
  });
  return {
    worker,
    gate,
    gatedInstance,
    implementations,
  };
}

afterEach(() => { vi.unstubAllGlobals(); });

describe("kernel telemetry entry authority", () => {
  it.each([
    ["wasm32", 4],
    ["wasm64", 8],
  ] as const)(
    "%s queries telemetry through one exact entry",
    (_name, pointerWidth) => {
      const getExitStatus = vi.fn(() => 1);
      const harness = makeHarness(pointerWidth, {
        implementations: {
          kernel_get_process_exit_status: getExitStatus,
        },
      });

      expect(harness.worker.processExitStatus(47)).toBe(1);
      expect(getExitStatus).toHaveBeenCalledExactlyOnceWith(47);
    },
  );

  it("rejects result-bearing telemetry during a live export without queueing it", async () => {
    const exitStatus = vi.fn(() => 1);
    const caught: unknown[] = [];
    let harness!: TelemetryHarness;
    harness = makeHarness(4, {
      implementations: {
        kernel_get_process_exit_status: exitStatus,
        kernel_kgpu_state: () => {
          try {
            harness.worker.processExitStatus(51);
          } catch (error) {
            caught.push(error);
          }
          return 0;
        },
      },
    });

    (
      harness.gatedInstance.exports.kernel_kgpu_state as () => number
    )();
    await Promise.resolve();

    expect(caught).toHaveLength(1);
    for (const error of caught) {
      expect(error).toBeInstanceOf(KernelReentrantEntryError);
    }
    expect(exitStatus).not.toHaveBeenCalled();

    expect(harness.worker.processExitStatus(51)).toBe(1);
  });
});
