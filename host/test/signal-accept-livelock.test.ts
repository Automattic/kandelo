/**
 * Regression coverage for signal and pipe wakeups that snapshot retry maps.
 *
 * A blocked accept can synchronously re-park under the same channel key.
 * Iterating a live Map after deleting and reinserting that key revisits it
 * forever, wedging the dedicated kernel worker. These tests use a genuine
 * gated Wasm instance and the sealed worker's exact test authority; they do
 * not replace methods or install raw kernel exports on the worker.
 */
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
  CHANNEL_STATUS_PENDING,
  CH_ARGS,
  CH_ARGS_COUNT,
  CH_ARG_SIZE,
  CH_ERRNO,
  CH_RETURN,
  CH_STATUS,
  CH_TOTAL_SIZE,
} from "../src/generated/abi";
import {
  createKernelScratchTestInstance,
} from "./support/kernel-scratch-instance";
import { playGuestsOf } from "./support/mock-channels";
import { reportEnds } from "./support/ended-processes";
const SIGTERM = 15;
const ESRCH = 3;
const SCRATCH_OFFSET = 4096;

interface TestChannel {
  readonly pid: number;
  readonly memory: WebAssembly.Memory;
  source: WebAssembly.Memory;
  readonly channelOffset: number;
  i32View: Int32Array;
  handling: boolean;
}

interface SignalHarness {
  readonly worker: ReturnType<typeof createCentralizedKernelWorkerTestDouble>;
  readonly implementations: Record<string, unknown>;
  /** Have the kernel report that a process ended. */
  readonly end: (pid: number, status: number) => void;
  readonly completeChannel: ReturnType<typeof vi.fn>;
  readonly onExit: ReturnType<typeof vi.fn>;
  readonly onKernelFatal: ReturnType<typeof vi.fn>;
  readonly kernelMemory: WebAssembly.Memory;
}

function createSharedMemory(): WebAssembly.Memory {
  return new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });
}

function createChannel(
  pid: number,
  channelOffset = 0,
  memory = createSharedMemory(),
): TestChannel {
  const channel: TestChannel = {
    source: memory,
    pid,
    memory,
    channelOffset,
    i32View: new Int32Array(
      memory.buffer,
      channelOffset,
      CH_TOTAL_SIZE / Int32Array.BYTES_PER_ELEMENT,
    ),
    handling: true,
  };
  const view = new DataView(memory.buffer, channelOffset);
  view.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
  for (let index = 0; index < CH_ARGS_COUNT; index++) {
    view.setBigInt64(CH_ARGS + index * CH_ARG_SIZE, 0n, true);
  }
  return channel;
}

function createWorkerHarness(
  options: { readonly excludedExports?: readonly string[] } = {},
): SignalHarness {
  const kernelMemory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
  const completeChannel = vi.fn();
  const onExit = vi.fn();
  const onKernelFatal = vi.fn();
  const implementations: Record<string, unknown> = {};
  implementations.kernel_set_current_tid = () => 0;
  implementations.kernel_handle_channel = (
    pointer: number | bigint,
  ) => {
    const view = new DataView(kernelMemory.buffer, Number(pointer));
    view.setBigInt64(CH_RETURN, 0n, true);
    view.setUint32(CH_ERRNO, 0, true);
    return 0;
  };
  implementations.kernel_get_process_exit_signal = () => -1;
  implementations.kernel_get_process_exit_status = () => -1;
  implementations.kernel_get_parent_pid = () => 0;
  implementations.kernel_dequeue_signal = () => 0;
  implementations.kernel_drain_wakeup_events = () => 0;
  implementations.kernel_wait_next_timeout_ns = () => -1n;
  const { end } = reportEnds(implementations, kernelMemory, () => 0);

  const gate = new KernelEntryGate();
  const rawInstance = createKernelScratchTestInstance(
    4,
    kernelMemory,
    () => implementations,
    () => SCRATCH_OFFSET,
    4,
    undefined,
    options.excludedExports,
  );
  const gatedInstance = createKernelEntryGatedInstance(rawInstance, gate);
  const scratch = allocateKernelScratchRegion(
    kernelMemory,
    gatedInstance.exports.kernel_alloc_scratch as
      (capacity: number) => number,
    CH_TOTAL_SIZE,
    4,
    "signal wake test scratch",
    gatedInstance,
  );
  const worker = createCentralizedKernelWorkerTestDouble({
    callbacks: { onExit, onKernelFatal },
  });
  playGuestsOf(worker);
  worker.testAuthority.initializeKernelForTest({
    instance: gatedInstance,
    gate,
    mainScratch: scratch,
    tcpScratch: scratch,
  });
  worker.testAuthority.configureScratchBoundaryHooksForTest({
    completeChannel,
  });
  return {
    worker,
    implementations,
    end,
    completeChannel,
    onExit,
    onKernelFatal,
    kernelMemory,
  };
}

function mutableState(harness: SignalHarness) {
  return harness.worker as unknown as {
    processes: Map<number, {
      pid: number;
      memory: WebAssembly.Memory;
      channels: TestChannel[];
      ptrWidth: 4 | 8;
    }>;
    activeChannels: TestChannel[];
    channelTids: Map<string, number>;
    pendingPollRetries: Map<TestChannel, {
      timer: ReturnType<typeof setTimeout> | null;
      channel: TestChannel;
      pipeIndices: number[];
      acceptIndices?: number[];
    }>;
    pendingSelectRetries: Map<TestChannel, {
      timer: ReturnType<typeof setTimeout> | null;
      channel: TestChannel;
      origArgs: number[];
      syscallNr: number;
    }>;
    currentHandlePid: number;
  };
}

function registerProcess(
  harness: SignalHarness,
  pid: number,
  channels: TestChannel[],
): void {
  const state = mutableState(harness);
  state.processes.set(pid, {
    pid,
    memory: channels[0]!.memory, source: channels[0]!.source,
    channels,
    ptrWidth: 4,
  });
  state.activeChannels.push(...channels);
  channels.forEach((channel, index) => {
    state.channelTids.set(
      `${pid}:${channel.channelOffset}`,
      index === 0 ? pid : pid + index,
    );
  });
}

describe("signal delivery to a process blocked in accept()", () => {

  it("reports a process that a signal ended, although it is reaped already", () => {
    const harness = createWorkerHarness();
    const pid = 52;
    const channel = createChannel(pid);
    registerProcess(harness, pid, [channel]);
    let exited = false;
    harness.implementations.kernel_get_process_exit_signal = () => {
      // A parent that waited has reaped it.
      return exited ? -ESRCH : -1;
    };

    exited = true;
    harness.end(pid, 128 + SIGTERM);
    harness.worker.testAuthority.drainWakeupEventsForTest();

    expect(harness.onExit).toHaveBeenCalledWith(pid, 128 + SIGTERM);
  });
});
