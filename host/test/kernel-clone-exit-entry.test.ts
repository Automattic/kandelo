import { afterEach, describe, expect, it, vi } from "vitest";

import {
  createCentralizedKernelWorkerTestDouble,
  type CentralizedKernelCallbacks,
} from "../src/kernel-worker";
import {
  createKernelEntryGatedInstance,
  KernelEntryGate,
  KernelReentrantEntryError,
} from "../src/kernel-entry-gate";
import { allocateKernelScratchRegion } from "../src/kernel-scratch";
import {
  ABI_SYSCALLS,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_PENDING,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_DATA,
  CH_ERRNO,
  CH_RETURN,
  CH_SIG_HANDLER,
  CH_SIG_SIGNUM,
  CH_STATUS,
  CH_SYSCALL,
  CH_TOTAL_SIZE,
  PROCESS_STATE_EXITED,
} from "../src/generated/abi";
import { createKernelScratchTestInstance } from "./support/kernel-scratch-instance";
import { playGuestsOf } from "./support/mock-channels";
import { reportEnds } from "./support/ended-processes";

const KERNEL_EXPORT_NAMES = [
  "kernel_commit_process_exit",
  "kernel_dequeue_signal",
  "kernel_drain_wait_completions",
  "kernel_settle",
  "kernel_get_parent_pid",
  "kernel_get_process_exit_signal",
  "kernel_get_process_exec_generation",
  "kernel_get_process_exit_status",
  "kernel_get_process_state",
  "kernel_give_back_thread_slot",
  "kernel_handle_channel",
  "kernel_machine_request_end",
  "kernel_set_current_tid",
  "kernel_syscall_history",
  "kernel_process_detached",
  "kernel_thread_exit",
  "kernel_trace_syscall",
  "kernel_wait_next_timeout_ns",
] as const;

afterEach(() => {
  vi.restoreAllMocks();
});

interface TestChannel {
  readonly pid: number;
  readonly tid: number;
  readonly memory: WebAssembly.Memory;
  source: WebAssembly.Memory;
  readonly channelOffset: number;
  i32View: Int32Array;
}

interface LifecycleHarness {
  readonly worker: Record<string, any>;
  readonly channel: TestChannel;
  readonly kernelMemory: WebAssembly.Memory;
  readonly implementations: Record<string, unknown>;
  readonly gate: KernelEntryGate;
}

function kernelPointer(
  pointerWidth: 4 | 8,
  value: number,
): number | bigint {
  return pointerWidth === 8 ? BigInt(value) : value;
}

function makeHarness(
  pointerWidth: 4 | 8,
  callbacks: CentralizedKernelCallbacks,
  implementations: Record<string, unknown>,
): LifecycleHarness {
  const processMemory = new WebAssembly.Memory({
    initial: 4,
    maximum: 4,
    shared: true,
  });
  const channel: TestChannel = {
    source: processMemory,
    pid: 41,
    tid: 41,
    memory: processMemory,
    channelOffset: 0,
    i32View: new Int32Array(processMemory.buffer),
  };
  const kernelMemory = new WebAssembly.Memory({
    initial: 4,
    maximum: 4,
  });
  const mutableImplementations: Record<string, unknown> = {
    kernel_commit_process_exit: (status: number) => status & 0xff,
    kernel_dequeue_signal: () => 0,
    kernel_settle: () => 0,
    kernel_get_parent_pid: () => 0,
    kernel_get_process_exit_signal: () => -1,
    kernel_get_process_state: () => PROCESS_STATE_EXITED,
    kernel_handle_channel: () => 0,
    kernel_machine_request_end: () => {},
    kernel_set_current_tid: () => 0,
    // The kernel records each syscall for its trace and history
    // (crates/runtime-core/src/syscall_trace.rs); these fixtures keep none.
    kernel_trace_syscall: () => undefined,
    kernel_wait_next_timeout_ns: () => -1n,
    kernel_syscall_history: () => 0,
    kernel_process_detached: () => undefined,
    kernel_thread_exit: () => 0,
    ...implementations,
  };
  reportEnds(mutableImplementations, kernelMemory, () => 0);
  const gate = new KernelEntryGate();
  const rawInstance = createKernelScratchTestInstance(
    pointerWidth,
    kernelMemory,
    () => mutableImplementations,
    () => kernelPointer(pointerWidth, 4_096),
    4,
    KERNEL_EXPORT_NAMES,
  );
  const gatedInstance = createKernelEntryGatedInstance(rawInstance, gate);
  const mainScratch = allocateKernelScratchRegion(
    kernelMemory,
    gatedInstance.exports.kernel_alloc_scratch as
      (capacity: number) => number | bigint,
    CH_TOTAL_SIZE,
    pointerWidth,
    "clone/exit entry test scratch",
    gatedInstance,
  );
  const worker = createCentralizedKernelWorkerTestDouble({
    callbacks,
  }) as unknown as Record<string, any>;
  Object.assign(worker, {
    currentHandlePid: 0,
    pendingSelectRetries: new Map(),
    processes: new Map([[channel.pid, {
      pid: channel.pid,
      memory: channel.memory, source: channel.source,
      execGeneration: 0n,
      channels: [channel],
      ptrWidth: pointerWidth,
    }]]),
    relistenBatchSize: 64,
    relistenCount: 0,
    listenOnChannel: () => {},
  });
  playGuestsOf(worker);
  worker.testAuthority.initializeKernelForTest({
    instance: gatedInstance,
    gate,
    mainScratch,
    tcpScratch: mainScratch,
  });
  return {
    worker,
    channel,
    kernelMemory,
    implementations: mutableImplementations,
    gate,
  };
}

function writeSyscall(
  channel: TestChannel,
  syscall: number,
  args: readonly bigint[],
): void {
  const view = new DataView(
    channel.memory.buffer,
    channel.channelOffset,
  );
  view.setInt32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
  view.setUint32(CH_SYSCALL, syscall, true);
  for (let index = 0; index < 6; index++) {
    view.setBigInt64(
      CH_ARGS + index * CH_ARG_SIZE,
      args[index] ?? 0n,
      true,
    );
  }
}

function channelResult(channel: TestChannel): {
  readonly status: number;
  readonly result: number;
  readonly errno: number;
} {
  const view = new DataView(
    channel.memory.buffer,
    channel.channelOffset,
  );
  return {
    status: view.getUint32(CH_STATUS, true),
    result: Number(view.getBigInt64(CH_RETURN, true)),
    errno: view.getUint32(CH_ERRNO, true),
  };
}

async function flushLifecycleContinuations(): Promise<void> {
  for (let index = 0; index < 8; index++) {
    await Promise.resolve();
  }
}

describe("exit entry authority", () => {
  it.each([4, 8] as const)("retires parked and later sibling requests without repeating Rust exit for width %s", async width => {
    const commit = vi.fn((status: number) => status & 0xff);
    const onExit = vi.fn();
    const dispatch = vi.fn(() => 0);
    const harness = makeHarness(width, { onExit }, {
      kernel_commit_process_exit: commit,
      kernel_handle_channel: dispatch,
    });
    const sibling: TestChannel = {
      ...harness.channel,
      tid: 72,
      channelOffset: CH_TOTAL_SIZE,
    };
    const lateSibling: TestChannel = {
      ...harness.channel,
      tid: 73,
      channelOffset: 2 * CH_TOTAL_SIZE,
    };
    harness.worker.processes.get(harness.channel.pid).channels.push(sibling, lateSibling);
    const relisten = vi.fn();
    harness.worker.testAuthority.configureScratchBoundaryHooksForTest({ relistenChannel: relisten });
    writeSyscall(sibling, ABI_SYSCALLS.Read, [99n]);
    writeSyscall(lateSibling, ABI_SYSCALLS.Read, [98n]);
    new DataView(lateSibling.memory.buffer, lateSibling.channelOffset)
      .setInt32(CH_STATUS, CHANNEL_STATUS_COMPLETE, true);
    writeSyscall(harness.channel, ABI_SYSCALLS.ExitGroup, [7n]);

    harness.worker.handleSyscall(harness.channel);
    expect(commit).toHaveBeenCalledExactlyOnceWith(7);
    expect(onExit).toHaveBeenCalledExactlyOnceWith(harness.channel.pid, 7);
    expect(channelResult(sibling)).toEqual({ status: CHANNEL_STATUS_COMPLETE, result: -1, errno: 4 });
    const siblingView = new DataView(sibling.memory.buffer, sibling.channelOffset);
    expect(siblingView.getUint32(CH_SIG_SIGNUM, true)).toBe(9);
    expect(siblingView.getUint32(CH_SIG_HANDLER, true)).toBe(0);
    expect(relisten).toHaveBeenCalledWith(sibling);

    writeSyscall(lateSibling, ABI_SYSCALLS.Write, [98n]);
    harness.worker.handleSyscall(lateSibling);
    expect(channelResult(lateSibling)).toEqual({ status: CHANNEL_STATUS_COMPLETE, result: -1, errno: 4 });
    expect(new DataView(lateSibling.memory.buffer, lateSibling.channelOffset).getUint32(CH_SIG_SIGNUM, true)).toBe(9);
    expect(relisten).toHaveBeenCalledWith(lateSibling);

    for (const retired of [sibling, lateSibling]) {
      writeSyscall(retired, ABI_SYSCALLS.Exit, [137n]);
      harness.worker.handleSyscall(retired);
      expect(channelResult(retired)).toEqual({ status: CHANNEL_STATUS_COMPLETE, result: 0, errno: 0 });
    }
    expect(commit).toHaveBeenCalledOnce();
    expect(onExit).toHaveBeenCalledOnce();
    expect(dispatch).not.toHaveBeenCalled();
  });

  it.each([
    [4, ABI_SYSCALLS.Exit], [4, ABI_SYSCALLS.ExitGroup],
    [8, ABI_SYSCALLS.Exit], [8, ABI_SYSCALLS.ExitGroup],
  ] as const)("commits a pending exit exactly once after terminal admission for width %s syscall %s", async (width, syscall) => {
    const commit = vi.fn((status: number) => status & 0xff);
    const onExit = vi.fn();
    const harness = makeHarness(width, { onExit }, { kernel_commit_process_exit: commit });
    writeSyscall(harness.channel, syscall, [7n]);
    await harness.worker.beginKernelTeardown();
    expect(commit).not.toHaveBeenCalled();
    harness.worker.handleSyscall(harness.channel);
    harness.worker.handleSyscall(harness.channel);
    expect(commit).toHaveBeenCalledExactlyOnceWith(7);
    expect(onExit).toHaveBeenCalledExactlyOnceWith(harness.channel.pid, 7);
    expect(channelResult(harness.channel).status).toBe(CHANNEL_STATUS_COMPLETE);
    expect(harness.worker.processes.get(harness.channel.pid).ended).toBe(7);
  });

  it.each([
    ["wasm32", 4],
    ["wasm64", 8],
  ] as const)(
    "%s publishes a complete exit before detached host callbacks",
    async (_name, pointerWidth) => {
      const order: string[] = [];
      const later = vi.fn(() => { order.push("queued ingress"); });
      const exitSignal = vi.fn((_pid: number) => -1);
      let callbackReentryError: unknown;
      let orderAtCallback: string[] = [];
      let harness!: LifecycleHarness;
      const onExit = vi.fn((pid: number, status: number) => {
        order.push("host exit callback");
        orderAtCallback = [...order];
        expect(pid).toBe(harness.channel.pid);
        expect(status).toBe(7);
        expect(harness.worker.processes.get(pid).ended).toBe(7);
        expect(channelResult(harness.channel).status).toBe(
          CHANNEL_STATUS_COMPLETE,
        );
        try {
          harness.worker.isProcessExecutionActive(1);
        } catch (error) {
          callbackReentryError = error;
        }
        harness.worker.requests.end(9);
        expect(later).not.toHaveBeenCalled();
      });
      harness = makeHarness(
        pointerWidth,
        { onExit },
        {
          kernel_commit_process_exit: (status: number) => {
            order.push("Rust exit commit");
            return status & 0xff;
          },
          kernel_settle: () => {
            order.push("Rust settles");
            return 0;
          },
          kernel_get_process_exit_signal: exitSignal,
          kernel_get_parent_pid: () => {
            order.push("Rust parent query");
            return 0;
          },
          kernel_get_process_state: () => {
            order.push("Rust state proof");
            return PROCESS_STATE_EXITED;
          },
          kernel_machine_request_end: later,
        },
      );
      writeSyscall(harness.channel, ABI_SYSCALLS.Exit, [7n]);

      harness.worker.handleSyscall(harness.channel);

      expect(orderAtCallback).toEqual([
        "Rust exit commit",
        "Rust settles",
        // It says that nothing is left.
        "Rust settles",
        "host exit callback",
      ]);
      expect(callbackReentryError).toBeInstanceOf(
        KernelReentrantEntryError,
      );
      expect(exitSignal).not.toHaveBeenCalledWith(1);

      await flushLifecycleContinuations();

      expect(later).toHaveBeenCalledOnce();
      expect(order.at(-1)).toBe("queued ingress");
      expect(order.indexOf("host exit callback")).toBeLessThan(
        order.indexOf("queued ingress"),
      );
    },
  );
});
