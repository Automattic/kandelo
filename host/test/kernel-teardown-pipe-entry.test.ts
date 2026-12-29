import { EXIT_RETIRE_SIGNAL_CODE } from "../src/worker-protocol";
import { describe, expect, it, vi } from "vitest";

import {
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,
} from "../src/kernel-entry-gate";
import {
  allocateKernelScratchRegion,
} from "../src/kernel-scratch";
import {
  ABI_SYSCALLS,
  CHANNEL_STATUS_PENDING,
  CHANNEL_STATUS_COMPLETE,
  CH_ARGS,
  CH_ARGS_COUNT,
  CH_ARG_SIZE,
  CH_ERRNO,
  CH_RETURN,
  CH_SIG_HANDLER,
  CH_SIG_SI_CODE,
  CH_SIG_SIGNUM,
  CH_STATUS,
  CH_SYSCALL,
  CH_TOTAL_SIZE,
} from "../src/generated/abi";
import {
  createKernelScratchTestInstance,
} from "./support/kernel-scratch-instance";
import { mockChannels } from "./support/mock-channels";

const PID = 41;
const SCRATCH_OFFSET = 4096;

interface TestChannel {
  readonly pid: number;
  readonly memory: WebAssembly.Memory;
  source: WebAssembly.Memory;
  readonly channelOffset: number;
  i32View: Int32Array;
  handling: boolean;
}

interface EntryHarness {
  readonly worker: ReturnType<typeof createCentralizedKernelWorkerTestDouble>;
  readonly gate: KernelEntryGate;
  readonly gatedInstance: WebAssembly.Instance;
  readonly implementations: Record<string, unknown>;
  readonly channel: TestChannel;
  readonly channelView: DataView;
  readonly serve: ReturnType<typeof vi.fn>;
  readonly retired: ReturnType<typeof vi.fn>;
}

function makeHarness(): EntryHarness {
  const kernelMemory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
  const processMemory = new WebAssembly.Memory({
    initial: 2,
    maximum: 2,
    shared: true,
  });
  const channel: TestChannel = {
    source: processMemory,
    pid: PID,
    memory: processMemory,
    channelOffset: 0,
    i32View: new Int32Array(
      processMemory.buffer,
      0,
      CH_TOTAL_SIZE / Int32Array.BYTES_PER_ELEMENT,
    ),
    handling: true,
  };
  const channelView = new DataView(processMemory.buffer);
  channelView.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
  channelView.setUint32(CH_SYSCALL, ABI_SYSCALLS.Getpid, true);
  for (let index = 0; index < CH_ARGS_COUNT; index++) {
    channelView.setBigInt64(CH_ARGS + index * CH_ARG_SIZE, 0n, true);
  }

  const kernelBytes = new Uint8Array(kernelMemory.buffer);
  const serve = vi.fn(() => [PID, 0] as const);
  const { exports } = mockChannels(() => processMemory, serve);
  const retired = vi.spyOn(exports, "kernel_channel_retire");
  const implementations: Record<string, unknown> = {
    ...exports,
    kernel_get_process_exit_status: () => -1,
    kernel_settle: () => 0,
    kernel_is_fd_nonblock: () => 0,
  };
  const gate = new KernelEntryGate();
  const rawInstance = createKernelScratchTestInstance(
    4,
    kernelMemory,
    () => implementations,
    () => SCRATCH_OFFSET,
  );
  const gatedInstance = createKernelEntryGatedInstance(rawInstance, gate);
  const scratch = allocateKernelScratchRegion(
    kernelMemory,
    gatedInstance.exports.kernel_alloc_scratch as
      (capacity: number) => number,
    CH_TOTAL_SIZE,
    4,
    "teardown/pipe entry test scratch",
    gatedInstance,
  );
  const worker = createCentralizedKernelWorkerTestDouble();
  worker.testAuthority.initializeKernelForTest({
    instance: gatedInstance,
    gate,
    mainScratch: scratch,
    tcpScratch: scratch,
  });
  const state = worker as unknown as {
    processes: Map<number, {
      pid: number;
      memory: WebAssembly.Memory;
      channels: TestChannel[];
      ptrWidth: 4 | 8;
    }>;
    activeChannels: TestChannel[];
    pendingPollRetries: Map<
      TestChannel,
      {
        timer: null;
        channel: TestChannel;
        pipeIndices: number[];
        acceptIndices: number[];
      }
    >;
  };
  state.processes = new Map([[
    PID,
    {
      pid: PID,
      memory: processMemory, source: processMemory,
      execGeneration: 0n, channels: [channel],
      ptrWidth: 4,
    },
  ]]);
  state.activeChannels = [channel];

  // Ensure the kernel scratch was not accidentally aliased to process state.
  expect(kernelBytes.buffer).not.toBe(processMemory.buffer);
  return {
    worker,
    gate,
    gatedInstance,
    implementations,
    channel,
    channelView,
    serve,
    retired,
  };
}

describe("teardown and pipe notifications at the kernel entry gate", () => {
  it("defers teardown behind an active export and resolves after its wake publication", async () => {
    const harness = makeHarness();
    let teardown!: Promise<void>;
    harness.implementations.kernel_is_fd_nonblock = () => {
      teardown = harness.worker.beginKernelTeardown();
      expect(harness.retired).not.toHaveBeenCalled();
      expect(harness.channelView.getUint32(CH_SIG_SIGNUM, true)).toBe(0);
      return 0;
    };
    const outer = harness.gatedInstance.exports.kernel_is_fd_nonblock as
      (pid: number, fd: number) => number;

    expect(outer(0, 0)).toBe(0);
    expect(harness.retired).not.toHaveBeenCalled();
    await teardown;

    expect(harness.retired).toHaveBeenCalledOnce();
    expect(harness.channelView.getUint32(CH_SIG_SIGNUM, true)).toBe(9);
    expect(harness.channelView.getInt32(CH_ERRNO, true)).toBe(4);
  });
});
