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
import { HOST_INPUT_WIRE } from "../src/generated/abi";
import { evdevRecords } from "../src/input/host-input";

const TELEMETRY_EXPORT_NAMES = [
  "kernel_input_report",
  "kernel_process_secure_exec",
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
    kernel_input_report: () => 0,
    kernel_process_secure_exec: () => 0,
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
    "%s queries telemetry through one exact entry and validates results outside it",
    (_name, pointerWidth) => {
      const getSecureExec = vi.fn(() => 1);
      const harness = makeHarness(pointerWidth, {
        implementations: {
          kernel_process_secure_exec: getSecureExec,
        },
      });

      expect(harness.worker.processSecureExec(47)).toBe(true);
      expect(getSecureExec).toHaveBeenCalledExactlyOnceWith(47);

      for (const invalidMarker of [-3, 2]) {
        const invalidHarness = makeHarness(pointerWidth, {
          implementations: {
            kernel_process_secure_exec: () => invalidMarker,
          },
        });
        expect(() => invalidHarness.worker.processSecureExec(47)).toThrow(
          /secure-exec query pid=47 failed/,
        );
      }
    },
  );

  it("rejects result-bearing telemetry during a live export without queueing it", async () => {
    const secureExec = vi.fn(() => 1);
    const caught: unknown[] = [];
    let harness!: TelemetryHarness;
    harness = makeHarness(4, {
      implementations: {
        kernel_process_secure_exec: secureExec,
        kernel_kgpu_state: () => {
          try {
            harness.worker.processSecureExec(51);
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
    expect(secureExec).not.toHaveBeenCalled();

    expect(harness.worker.processSecureExec(51)).toBe(true);
  });

  it("reports a list of input events once", () => {
    const report = vi.fn((_pointer: number, _length: number) => 0);
    const harness = makeHarness(4, {
      exportNames: ["kernel_input_report"],
      implementations: { kernel_input_report: report },
    });
    harness.worker.reportInput(evdevRecords([1, 2, 0, 3], [1, 0, 0, 0]));
    expect(report.mock.calls.map(([, length]) => length)).toEqual([2 * HOST_INPUT_WIRE.headerBytes]);
  });
});
