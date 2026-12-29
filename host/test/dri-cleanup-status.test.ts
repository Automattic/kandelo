/*
 * The kernel retires DRI objects at close, munmap and exit, then asks
 * the host to release the host-side state (a master grant; framebuffer
 * views and the presenter at exec and exit). The host holds nothing of a
 * buffer object, so BO releases never reach it. The kernel has already
 * moved on: it reuses the identity the object named. A host that cannot
 * finish the release holds state
 * nothing can release again, so it is a fatal host fault: the import throws
 * with a diagnostic naming the operation, pid, object and reason, and the
 * fault is latched through onHostFault, which the kernel worker turns into
 * its kernel-fatal shutdown on Node and in the browser alike.
 */
import { describe, expect, it, vi } from "vitest";

import { createWasmPosixKernelTestHarness, WasmPosixKernel } from "../src/kernel";
import { createCentralizedKernelWorkerTestDouble } from "../src/kernel-worker";
import { DRI_CLEANUP_COMPLETE } from "../src/generated/abi";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";

function harness() {
  const memory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
  const onHostFault = vi.fn();
  const kernel = createWasmPosixKernelTestHarness({
    io: {} as any,
    callbacks: { onHostFault } as any,
    memory,
    pointerWidth: 4,
    instance: createKernelScratchTestInstance(4, memory, () => ({}), () => 4096),
  }) as WasmPosixKernel & Record<string, any>;
  const imports = kernel.testAuthority.buildImportObject(memory) as {
    env: Record<string, (...args: any[]) => any>;
  };
  return { kernel, env: imports.env, onHostFault };
}

/** Run `call`, require it to throw, and require the same error to have been
 * latched through onHostFault before it propagated. */
function expectFatal(onHostFault: ReturnType<typeof vi.fn>, call: () => unknown, message: RegExp): Error {
  let thrown: unknown;
  try { call(); } catch (error) { thrown = error; }
  expect(thrown, "the cleanup reported an outcome instead of a fatal fault").toBeInstanceOf(Error);
  expect((thrown as Error).message).toMatch(message);
  expect(onHostFault).toHaveBeenCalledWith(thrown);
  return thrown as Error;
}

describe("host_kms_* cleanup", () => {
  it("drop_master completes for the current grant and for a superseded one", () => {
    const { kernel, env, onHostFault } = harness();
    kernel.kms.setMaster(10, 1n, 1n);
    kernel.kms.setMaster(10, 1n, 2n);
    expect(env.host_kms_drop_master(10, 1n, 1n)).toBe(DRI_CLEANUP_COMPLETE);
    expect(kernel.kms.getMasterLeaseId()).toBe(2n);
    expect(env.host_kms_drop_master(10, 1n, 2n)).toBe(DRI_CLEANUP_COMPLETE);
    expect(kernel.kms.getMasterFileId()).toBeNull();
    expect(onHostFault).not.toHaveBeenCalled();
  });

  it("drop_master of an identity the kernel never issues is fatal", () => {
    const { env, onHostFault } = harness();
    expectFatal(onHostFault, () => env.host_kms_drop_master(10, 0n, 1n),
      /^DRI cleanup fault: kms_drop_master of master grant 1 \(file 0\) for pid 10: Missing DRM release file identity$/);
  });
});

describe("exec and exit device-view release", () => {
  it("is fatal when an exec cannot release a framebuffer view", () => {
    const { kernel, onHostFault } = harness();
    vi.spyOn(kernel.framebuffers, "unbind").mockImplementation(() => { throw new Error("view fault"); });
    expectFatal(onHostFault, () => kernel.releaseProcessViews(10, "exec"),
      /^DRI cleanup fault: exec device-view release of every framebuffer for pid 10: view fault$/);
  });
});

describe("kernel worker", () => {
  it("turns a host DRI fault into its kernel-fatal shutdown", async () => {
    const onKernelFatal = vi.fn();
    const worker = createCentralizedKernelWorkerTestDouble({ callbacks: { onKernelFatal } }) as any;
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1 });
    worker.processes.set(10, { memory, source: memory, channels: [] });
    vi.spyOn(worker.framebuffers, "unbind").mockImplementation(() => { throw new Error("view fault"); });
    expect(() => worker.releaseProcessViews(10, memory, "exec")).toThrow(/view fault/);
    await new Promise<void>(resolve => queueMicrotask(resolve));
    await Promise.resolve();
    expect(onKernelFatal).toHaveBeenCalledOnce();
    expect(onKernelFatal.mock.calls[0][0].message)
      .toMatch(/exec device-view release of every framebuffer for pid 10: view fault/);
  });
});
