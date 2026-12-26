import { describe, expect, it, vi } from "vitest";

import {
  CentralizedKernelWorker,
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import { WasmPosixKernel } from "../src/kernel";

type TestableCentralizedKernelWorker = CentralizedKernelWorker & {
  releaseProcessViews(
    pid: number,
    expectedMemory: WebAssembly.Memory,
    transition?: "exit" | "exec",
  ): boolean;
};

describe("process-owned device view teardown", () => {
  it("drops every device alias that can retain an exiting process generation", () => {
    const framebufferUnbind = vi.fn();
    const dropMaster = vi.fn();
    const retirePresenter = vi.fn();
    const kernel = Object.assign(
      Object.create(WasmPosixKernel.prototype),
      {
        callbacks: {},
        framebuffers: { unbind: framebufferUnbind },
        kms: {
          retirePresenter,
          dropMaster,
        },
      },
    ) as WasmPosixKernel;

    kernel.releaseProcessViews(41);

    expect(framebufferUnbind).toHaveBeenCalledWith(41);
    expect(dropMaster).not.toHaveBeenCalled();
    expect(retirePresenter).toHaveBeenCalledExactlyOnceWith(41);
  });

  it("refuses stale pid-only teardown after exec installs a new Memory", () => {
    const oldMemory = new WebAssembly.Memory({ initial: 1 });
    const newMemory = new WebAssembly.Memory({ initial: 1 });
    const releaseProcessViews = vi.fn();
    const worker = createCentralizedKernelWorkerTestDouble();
    Object.assign(worker, {
      processes: new Map([
        [41, { pid: 41, memory: newMemory, source: newMemory, channels: [] }],
      ]),
    });
    const kernel = new WasmPosixKernel({}, {});
    vi.spyOn(kernel, "releaseProcessViews").mockImplementation(
      releaseProcessViews,
    );
    worker.testAuthority.replaceKernelForScratchBoundaryTest(kernel);
    const testable = worker as unknown as TestableCentralizedKernelWorker;

    expect(testable.releaseProcessViews(41, oldMemory)).toBe(false);
    expect(releaseProcessViews).not.toHaveBeenCalled();

    expect(testable.releaseProcessViews(41, newMemory)).toBe(true);
    expect(releaseProcessViews).toHaveBeenCalledWith(41, "exit");

    releaseProcessViews.mockClear();
    expect(testable.releaseProcessViews(41, oldMemory, "exec")).toBe(false);
    expect(releaseProcessViews).not.toHaveBeenCalled();
    expect(testable.releaseProcessViews(41, newMemory, "exec")).toBe(true);
    expect(releaseProcessViews).toHaveBeenCalledWith(41, "exec");
  });
});
