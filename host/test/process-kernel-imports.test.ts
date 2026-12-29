import { describe, expect, it, vi } from "vitest";
import {
  CHANNEL_STATUS_COMPLETE,
  CH_ERRNO,
  CH_RETURN,
  CH_STATUS,
  CH_SYSCALL,
  HOST_INTERCEPTED_SYSCALLS,
  PROCESS_FORK_MODE_FORK,
  PROCESS_FORK_MODE_VFORK,
} from "../src/generated/abi";
import { buildKernelImportsForTest } from "../src/program/main";
import { GroupProcessAddressSpace } from "../src/program/process-address-space";

const EINVAL = 22;

it("refuses a grouped import set without a replica-bound translated wait", () => {
  const page = 65536;
  const memory = new WebAssembly.Memory({ initial: 16, maximum: 32, shared: true });
  const words = new Uint32Array(memory.buffer), root = page, pte = root / 4 + 16;
  words[root / 4] = 2;
  words[pte] = 4 * page | 3; words[pte + 1] = 6 * page | 3;
  const source = new GroupProcessAddressSpace({ memory, root, maximumPages: 32, assertLive: () => {} });
  expect(() => buildKernelImportsForTest(source, 64)).toThrow("replica-bound translated wait");
});

describe("process fork-mode import contract", () => {
  it("routes ordinary fork and vfork to distinct syscalls", () => {
    // A whole channel (CH_TOTAL_SIZE) spans more than one Wasm page.
    const memory = new WebAssembly.Memory({
      initial: 2,
      maximum: 2,
      shared: true,
    });
    const imports = buildKernelImportsForTest(memory, 0);
    const kernelFork = imports.kernel_fork as (mode: number) => number;
    const view = new DataView(memory.buffer);
    view.setBigInt64(CH_RETURN, 73n, true);
    view.setUint32(CH_ERRNO, 0, true);
    const wait = vi.spyOn(Atomics, "wait").mockImplementation(
      (array, index, expected) => {
        if (Atomics.load(array, index) !== expected) return "not-equal";
        Atomics.store(array, index, CHANNEL_STATUS_COMPLETE);
        return "ok";
      },
    );

    try {
      expect(kernelFork(PROCESS_FORK_MODE_FORK)).toBe(73);
      expect(view.getUint32(CH_SYSCALL, true)).toBe(
        HOST_INTERCEPTED_SYSCALLS.SYS_FORK,
      );
      expect(kernelFork(PROCESS_FORK_MODE_VFORK)).toBe(73);
      expect(view.getUint32(CH_SYSCALL, true)).toBe(
        HOST_INTERCEPTED_SYSCALLS.SYS_VFORK,
      );

      const waitsBeforeInvalidMode = wait.mock.calls.length;
      expect(kernelFork(2)).toBe(-EINVAL);
      expect(wait).toHaveBeenCalledTimes(waitsBeforeInvalidMode);
      expect(new Int32Array(memory.buffer)[CH_STATUS / 4]).toBe(0);
    } finally {
      wait.mockRestore();
    }
  });
});
