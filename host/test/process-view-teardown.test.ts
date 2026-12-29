import { describe, expect, it, vi } from "vitest";

import { createCentralizedKernelWorkerTestDouble } from "../src/kernel-worker";
import { WasmPosixKernel } from "../src/kernel";

type TestableCentralizedKernelWorker = {
  releaseProcessViews(pid: number, expectedMemory: WebAssembly.Memory): boolean;
};

describe("process-owned device view teardown", () => {
  it("refuses stale pid-only teardown after exec installs a new Memory", () => {
    const oldMemory = new WebAssembly.Memory({ initial: 1 });
    const newMemory = new WebAssembly.Memory({ initial: 1 });
    const worker = createCentralizedKernelWorkerTestDouble();
    Object.assign(worker, {
      processes: new Map([
        [41, { pid: 41, memory: newMemory, source: newMemory, channels: [] }],
      ]),
    });
    const kernel = new WasmPosixKernel({}, {});
    const unbind = vi.spyOn(kernel.framebuffers, "unbind");
    worker.testAuthority.replaceKernelForScratchBoundaryTest(kernel);
    const testable = worker as unknown as TestableCentralizedKernelWorker;

    expect(testable.releaseProcessViews(41, oldMemory)).toBe(false);
    expect(unbind).not.toHaveBeenCalled();

    expect(testable.releaseProcessViews(41, newMemory)).toBe(true);
    expect(unbind).toHaveBeenCalledExactlyOnceWith(41);
  });
});
