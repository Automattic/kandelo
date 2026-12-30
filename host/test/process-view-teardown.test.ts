import { describe, expect, it, vi } from "vitest";

import { createKernelDriverTestDouble } from "../src/kernel/driver";
import { KernelInstance } from "../src/kernel/instance";

type TestableKernelDriver = {
  releaseProcessViews(pid: number, expectedMemory: WebAssembly.Memory): boolean;
};

describe("process-owned device view teardown", () => {
  it("refuses stale pid-only teardown after exec installs a new Memory", () => {
    const oldMemory = new WebAssembly.Memory({ initial: 1 });
    const newMemory = new WebAssembly.Memory({ initial: 1 });
    const worker = createKernelDriverTestDouble();
    Object.assign(worker, {
      processes: new Map([
        [41, { pid: 41, memory: newMemory, source: newMemory, channels: [] }],
      ]),
    });
    const kernel = new KernelInstance({}, {});
    const unbind = vi.spyOn(kernel.framebuffers, "unbind");
    worker.testAuthority.replaceKernelForScratchBoundaryTest(kernel);
    const testable = worker as unknown as TestableKernelDriver;

    expect(testable.releaseProcessViews(41, oldMemory)).toBe(false);
    expect(unbind).not.toHaveBeenCalled();

    expect(testable.releaseProcessViews(41, newMemory)).toBe(true);
    expect(unbind).toHaveBeenCalledExactlyOnceWith(41);
  });
});
