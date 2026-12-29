import { describe, expect, it, vi } from "vitest";

import {
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,
  KernelReentrantEntryError,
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
    kernel_pty_create: () => 7,
    kernel_pty_master_read: () => 0,
    kernel_set_cwd: () => 0,
    kernel_set_process_credentials: () => 0,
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
      "kernel_pty_create",
      "kernel_pty_master_read",
      "kernel_set_cwd",
      "kernel_set_process_credentials",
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
    harness.implementations.kernel_set_cwd = () => {
      result = retryKernelEntryResult(() => harness.worker.reapHostOwnedExitedProcess(41),
        retry => scheduled.push(retry));
      expect(parent).not.toHaveBeenCalled();
      return 0;
    };
    harness.worker.setCwd(41, "/safe");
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
  it.each([
    ["wasm32", 4],
    ["wasm64", 8],
  ] as const)(
    "%s scopes PTY, cwd, and credential exports",
    (_name, pointerWidth) => {
      const harness = makeRootHarness(pointerWidth);
      const cwd = new TextEncoder().encode("/safe");
      const setupPty = vi.fn(() => 9);
      const setCredentials = vi.fn(() => 0);
      const setCwd = vi.fn((
        pid: number,
        pointer: number | bigint,
        length: number,
      ) => {
        expect(pid).toBe(41);
        expect(harness.kernelBytes.slice(
          Number(pointer),
          Number(pointer) + length,
        )).toEqual(cwd);
        return 0;
      });
      const readPty = vi.fn((
        ptyIndex: number,
        pointer: number | bigint,
        capacity: number,
      ) => {
        expect(ptyIndex).toBe(9);
        expect(capacity).toBe(4096);
        harness.kernelBytes.set([1, 2, 3], Number(pointer));
        return 3;
      });
      Object.assign(harness.implementations, {
        kernel_pty_create: setupPty,
        kernel_pty_master_read: readPty,
        kernel_set_cwd: setCwd,
        kernel_set_process_credentials: setCredentials,
      });

      expect(harness.worker.setupPty(41)).toBe(9);
      harness.worker.setCredentials(41, { uid: 501, gid: 20 });
      harness.worker.setCwd(41, "/safe");
      expect(harness.worker.ptyMasterRead(9)).toEqual(
        new Uint8Array([1, 2, 3]),
      );
      expect(setupPty).toHaveBeenCalledOnce();
      expect(setCredentials).toHaveBeenCalledWith(41, 501, 20);
      expect(setCwd).toHaveBeenCalledOnce();
      expect(readPty).toHaveBeenCalledOnce();
    },
  );

  it("rejects result-bearing reverse entry before any export runs", () => {
    const harness = makeRootHarness(4);
    const calls = Object.fromEntries(
      [
        "kernel_pty_create",
        "kernel_pty_master_read",
        "kernel_set_cwd",
        "kernel_set_process_credentials",
      ].map((name) => [name, vi.fn(() => 0)]),
    );
    Object.assign(harness.implementations, calls);

    harness.gate.invokeKernelExport("active outer export", () => {
      for (const operation of [
        () => harness.worker.setupPty(41),
        () => harness.worker.ptyMasterRead(7),
        () => harness.worker.setCwd(41, "/"),
        () => harness.worker.setCredentials(41, { uid: 1 }),
      ]) {
        expect(operation).toThrow(KernelReentrantEntryError);
      }
      return 0;
    });

    for (const call of Object.values(calls)) {
      expect(call).not.toHaveBeenCalled();
    }
  });

  it("keeps ordinary PTY/cwd/credential errnos process-local", () => {
    const harness = makeRootHarness(4);

    harness.implementations.kernel_pty_create = () => -12;
    expect(() => harness.worker.setupPty(41)).toThrow("errno 12");
    harness.implementations.kernel_pty_create = () => 11;
    expect(harness.worker.setupPty(41)).toBe(11);

    harness.implementations.kernel_set_cwd = () => -36;
    expect(() => harness.worker.setCwd(41, "/missing")).toThrow("errno 36");
    harness.implementations.kernel_set_cwd = () => 0;
    expect(() => harness.worker.setCwd(41, "/safe")).not.toThrow();

    harness.implementations.kernel_set_process_credentials = () => -1;
    expect(() =>
      harness.worker.setCredentials(41, { uid: 501 })
    ).toThrow("errno 1");
    harness.implementations.kernel_set_process_credentials = () => 0;
    expect(() =>
      harness.worker.setCredentials(41, { uid: 501 })
    ).not.toThrow();
  });

  it.each([
    {
      name: "PTY read",
      request: 4096,
      install(
        harness: RootHarness,
        result: (pointer: number | bigint, capacity: number) => number,
      ): void {
        harness.implementations.kernel_pty_master_read = (
          _ptyIndex: number,
          pointer: number | bigint,
          capacity: number,
        ) => result(pointer, capacity);
      },
      invoke(harness: RootHarness): unknown {
        return harness.worker.ptyMasterRead(7);
      },
    },
  ])(
    "accepts exact capacity and rejects capacity+1 for $name",
    ({ request, install, invoke }) => {
      const exact = makeRootHarness(4);
      install(exact, (pointer, capacity) => {
        expect(capacity).toBe(request);
        exact.kernelBytes.fill(0, Number(pointer), Number(pointer) + capacity);
        return capacity;
      });
      expect(() => invoke(exact)).not.toThrow();

      const oversized = makeRootHarness(4);
      install(oversized, (_pointer, capacity) => capacity + 1);
      let failure: unknown;
      try {
        invoke(oversized);
      } catch (error) {
        failure = error;
      }
      expect(failure).toBeInstanceOf(Error);
      expect((failure as Error & { cause?: unknown }).cause)
        .toBeInstanceOf(KernelScratchError);
    },
  );
});
