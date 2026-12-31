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
    kernel_drain_wakeup_events: () => 0,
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
  it("includes an already-exited parked worker in terminal retirement without dispatching Rust", async () => {
    const harness = makeHarness();
    harness.worker.processes.get(PID)!.ended = 0;
    expect(await harness.worker.beginKernelTeardown()).toEqual(new Set([PID]));
    expect(harness.serve).not.toHaveBeenCalled();
    expect(harness.retired).toHaveBeenCalledOnce();
    expect(harness.channelView.getUint32(CH_SIG_SIGNUM, true)).toBe(9);
    expect(harness.channelView.getUint32(CH_SIG_SI_CODE, true)).toBe(EXIT_RETIRE_SIGNAL_CODE);
  });

  it.each([ABI_SYSCALLS.Exit, ABI_SYSCALLS.ExitGroup])("does not overwrite an already-pending exit syscall %s", async syscall => {
    const harness = makeHarness();
    harness.channelView.setUint32(CH_SYSCALL, syscall, true);
    const relisten = vi.fn();
    harness.worker.testAuthority.configureScratchBoundaryHooksForTest({ relistenChannel: relisten });
    expect(await harness.worker.beginKernelTeardown()).toEqual(new Set([PID]));
    expect(harness.retired).not.toHaveBeenCalled();
    expect(harness.channelView.getUint32(CH_SIG_SIGNUM, true)).toBe(0);
    expect(relisten).toHaveBeenCalledExactlyOnceWith(harness.channel);
  });

  it("keeps a running process in the retirement set and cooperatively exits its later syscall", async () => {
    const harness = makeHarness();
    harness.channelView.setUint32(CH_STATUS, CHANNEL_STATUS_COMPLETE, true);
    expect(await harness.worker.beginKernelTeardown()).toEqual(new Set([PID]));
    expect(harness.retired).not.toHaveBeenCalled();
    harness.channelView.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
    harness.channelView.setUint32(CH_SYSCALL, ABI_SYSCALLS.Read, true);
    harness.worker.testAuthority.dispatchScratchBoundarySyscallForTest(harness.channel);
    expect(harness.serve).not.toHaveBeenCalled();
    expect(harness.channelView.getUint32(CH_SIG_SIGNUM, true)).toBe(9);
    expect(harness.retired).toHaveBeenCalledOnce();
    expect(harness.channelView.getInt32(CH_ERRNO, true)).toBe(4);
  });

  it("does not republish a terminal wake for a completed stale dispatch", async () => {
    const harness = makeHarness();
    harness.channelView.setUint32(CH_STATUS, CHANNEL_STATUS_COMPLETE, true);
    await harness.worker.beginKernelTeardown();
    harness.worker.testAuthority.dispatchScratchBoundarySyscallForTest(harness.channel);
    expect(harness.serve).not.toHaveBeenCalled();
    expect(harness.retired).not.toHaveBeenCalled();
  });
  it("defers teardown behind an active export and resolves after its wake publication", async () => {
    const harness = makeHarness();
    const getExitStatus = vi.fn(() => -1);
    harness.implementations.kernel_get_process_exit_status = getExitStatus;
    let teardown!: Promise<Set<number>>;

    harness.implementations.kernel_is_fd_nonblock = () => {
      teardown = harness.worker.killAllBlockedForTeardown();
      expect(getExitStatus).not.toHaveBeenCalled();
      expect(harness.retired).not.toHaveBeenCalled();
      expect(harness.channelView.getUint32(CH_SIG_SIGNUM, true)).toBe(0);
      return 0;
    };
    const outer = harness.gatedInstance.exports.kernel_is_fd_nonblock as
      (pid: number, fd: number) => number;

    expect(outer(0, 0)).toBe(0);
    expect(getExitStatus).not.toHaveBeenCalled();
    const woken = await teardown;

    expect(getExitStatus).toHaveBeenCalledOnce();
    expect(getExitStatus).toHaveBeenCalledWith(PID);
    expect(woken).toEqual(new Set([PID]));
    expect(harness.channelView.getUint32(CH_SIG_SIGNUM, true)).toBe(9);
    expect(harness.channelView.getUint32(CH_SIG_HANDLER, true)).toBe(0);
    expect(harness.retired).toHaveBeenCalledOnce();
    expect(harness.channelView.getInt32(CH_ERRNO, true)).toBe(4);
  });

  it.each(["all", "pid"])("%s teardown wakes an exited process without changing its recorded status", async mode => {
    const harness = makeHarness();
    const state = harness.worker as unknown as {
      processes: Map<number, unknown>;
      activeChannels: TestChannel[];
    };
    harness.worker.processes.get(PID)!.ended = 0;
    const exitStatus = vi.fn(() => 0);
    harness.implementations.kernel_get_process_exit_status = exitStatus;
    const woken = await (mode === "all"
      ? harness.worker.killAllBlockedForTeardown()
      : harness.worker.killBlockedProcessForTeardown(PID));

    expect(woken).toEqual(new Set([PID]));
    expect(harness.channelView.getInt32(CH_STATUS, true)).toBe(CHANNEL_STATUS_COMPLETE);
    expect(harness.channelView.getBigInt64(CH_RETURN, true)).toBe(-1n);
    expect(harness.channelView.getInt32(CH_ERRNO, true)).toBe(4);
    expect(harness.channelView.getUint32(CH_SIG_SIGNUM, true)).toBe(9);
    expect(harness.channelView.getUint32(CH_SIG_SI_CODE, true)).toBe(EXIT_RETIRE_SIGNAL_CODE);
    expect(harness.serve).not.toHaveBeenCalled();
    expect(exitStatus()).toBe(0);

    // Release the retired waitAsync listener after its registration disappears.
    state.processes.clear();
    state.activeChannels = [];
    Atomics.notify(harness.channel.i32View, CH_STATUS / 4);
  });
});
