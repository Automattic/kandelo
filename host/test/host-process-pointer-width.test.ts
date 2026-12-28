import { describe, expect, it, vi } from "vitest";
import {
  ABI_SYSCALLS,
  CHANNEL_SCALAR_SLOT_CONTRACTS,
  POSIX_NGROUPS_MAX,
  SYSCALL_ARGS,
} from "../src/generated/abi";
import {
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";

const PID = 73;

function sharedMemory(): WebAssembly.Memory {
  return new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });
}

function workerHarness(
  pointerWidth: 4 | 8 = 8,
  kernelPointerWidth: 4 | 8 = pointerWidth,
) {
  const memory = sharedMemory();
  const kernelMemory = new WebAssembly.Memory({
    initial: 2,
    maximum: 2,
  });
  const completeChannelRaw = vi.fn();
  const completeChannel = vi.fn();
  const relistenChannel = vi.fn();
  const kernelHandle = vi.fn();
  const kernelExports: Record<string, unknown> = {
    kernel_dequeue_signal: () => 0,
    kernel_get_process_exit_signal: () => -1,
    kernel_handle_channel: kernelHandle,
    kernel_set_current_tid: () => 0,
  };
  const worker = createCentralizedKernelWorkerTestDouble();
  installKernelWorkerTestScratch(
    worker,
    kernelMemory,
    128,
    kernelPointerWidth,
    {
      kernelExports,
    },
  );
  worker.testAuthority.configureScratchBoundaryHooksForTest({
    completeChannel,
    completeChannelRaw,
    relistenChannel,
  });
  const [processChannel] =
    worker.testAuthority.replaceProcessRegistrationForLifecycleTest({
      pid: PID,
      memory,
      channelOffsets: [0],
      pointerWidth,
    });
  return {
    completeChannel,
    completeChannelRaw,
    kernelHandle,
    kernelExports,
    memory,
    processChannel,
    relistenChannel,
    worker,
  };
}

describe("host process-pointer width", () => {
  it("uses process-size group counts and complete vector descriptors", () => {
    for (const syscall of [ABI_SYSCALLS.Getgroups, ABI_SYSCALLS.Setgroups]) {
      expect(CHANNEL_SCALAR_SLOT_CONTRACTS[syscall]?.[0]).toBe("process-size");
      expect(SYSCALL_ARGS[syscall]?.[0]?.size).toEqual({
        type: "arg",
        argIndex: 0,
        multiplier: 4,
      });
    }
    expect(SYSCALL_ARGS[ABI_SYSCALLS.Getgroups]?.[0]?.copyOutLength).toEqual({
      type: "return-value",
      multiplier: 4,
      maxValue: POSIX_NGROUPS_MAX,
    });
  });

  it("accepts only lossless mmap-style returned addresses for the caller", () => {
    const wasm64 = workerHarness(8);
    const highAddress = 0x1_0000_5000n;
    expect((wasm64.worker as any).normalizeKernelSyscallResult(
      wasm64.processChannel,
      ABI_SYSCALLS.Mmap,
      highAddress,
      0,
    )).toEqual({
      retVal: Number(highAddress),
      publicationRetVal: Number(highAddress),
      errVal: 0,
    });
    expect((wasm64.worker as any).normalizeKernelSyscallResult(
      wasm64.processChannel,
      ABI_SYSCALLS.Mremap,
      BigInt(Number.MAX_SAFE_INTEGER) + 1n,
      0,
    )).toEqual({ retVal: -1, publicationRetVal: -1, errVal: 75 });

    const wasm32 = workerHarness(4);
    expect((wasm32.worker as any).normalizeKernelSyscallResult(
      wasm32.processChannel,
      ABI_SYSCALLS.Brk,
      highAddress,
      0,
    )).toEqual({ retVal: -1, publicationRetVal: -1, errVal: 75 });
  });
});
