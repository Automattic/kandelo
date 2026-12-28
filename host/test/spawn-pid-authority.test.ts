import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";

import {
  type CentralizedKernelCallbacks,
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import { OwnedJobs } from "../src/owned-jobs";
import { WASM_PAGE_SIZE } from "../src/constants";
import { writeForkContinuationAnchor } from "../src/fork-continuation";
import { FORK_SAVE_BUFFER_SIZE } from "../src/process-memory";
import {
  CHANNEL_STATUS_PENDING,
  CH_ARGS,
  CH_ARGS_COUNT,
  CH_ARG_SIZE,
  CH_STATUS,
  CH_SYSCALL,
  ERRNO,
  HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS,
  HOST_INTERCEPTED_SYSCALLS,
  PROCESS_STATE_EXITED,
  PROCESS_STATE_RUNNING,
  WPK_FORK_LINKED_FRAME_POINTER_WIDTHS,
} from "../src/generated/abi";
import { initialProcessExecGeneration, installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const WASM32_CONTINUATION_HEADER_SIZE =
  WPK_FORK_LINKED_FRAME_POINTER_WIDTHS.find(({ bytes }) => bytes === 4)!
    .chunkHeaderSize;
const TEST_FORK_CONTINUATION =
  2 * WASM_PAGE_SIZE + WASM32_CONTINUATION_HEADER_SIZE;
describe("kernel task-ID authority", () => {
  it("returns the kernel-assigned PID for top-level process creation", () => {
    const createProcess = vi.fn(() => 912);
    const harness = createTaskAuthorityHarness({
      kernelExports: {
        kernel_create_process: createProcess,
      },
    });

    expect(harness.worker.createProcess()).toBe(912);
    expect(createProcess).toHaveBeenCalledOnce();
  });

  it("accepts ESRCH as idempotent success when Rust already removed a process", () => {
    const removeProcess = vi.fn(() => -3);
    const drainWakeups = vi.fn(() => 0);
    const harness = createTaskAuthorityHarness({
      kernelExports: {
        kernel_remove_process: removeProcess,
        kernel_drain_wakeup_events: drainWakeups,
      },
    });

    expect(() =>
      harness.worker.removeProcessFromKernelTable(912)
    ).not.toThrow();
    expect(removeProcess).toHaveBeenCalledWith(912);
    expect(drainWakeups).toHaveBeenCalledOnce();
  });

  it("fails closed when Rust rejects process removal for any other reason", () => {
    const removeProcess = vi.fn(() => -5);
    const drainWakeups = vi.fn(() => 0);
    const harness = createTaskAuthorityHarness({
      kernelExports: {
        kernel_remove_process: removeProcess,
        kernel_drain_wakeup_events: drainWakeups,
      },
    });

    expectEntryCause(
      () => harness.worker.removeProcessFromKernelTable(913),
      "Kernel could not remove process 913: errno 5",
    );
    expect(removeProcess).toHaveBeenCalledWith(913);
    expect(drainWakeups).not.toHaveBeenCalled();
  });

  it("routes Node and browser top-level spawns through Rust creation", () => {
    const nodeEntry = readFileSync(
      join(repoRoot, "host", "src", "node-kernel-worker-entry.ts"),
      "utf8",
    );
    const browserEntry = readFileSync(
      join(repoRoot, "host", "src", "browser-kernel-worker-entry.ts"),
      "utf8",
    );
    const browserProtocol = readFileSync(
      join(repoRoot, "host", "src", "browser-kernel-protocol.ts"),
      "utf8",
    );
    const spawnMessage = browserProtocol.match(
      /export interface SpawnMessage \{[\s\S]*?\n\}/,
    )?.[0];

    const launcher = readFileSync(join(repoRoot, "host", "src", "program-launcher.ts"), "utf8");
    expect(launcher).toContain("kernel.runProgram(");
    expect(nodeEntry).not.toMatch(/next(?:Child|Spawn)Pid/);
    expect(browserEntry).not.toMatch(/next(?:Child|Spawn)Pid/);
    expect(launcher).not.toMatch(/next(?:Child|Spawn)Pid/);
    expect(spawnMessage).toBeDefined();
    expect(spawnMessage).not.toMatch(/\bpid\??:/);
  });

  it("requires every kernel child-allocation path in the host adapter ABI", () => {
    const requiredAuthorityExports = [
      "kernel_launch_exec",
      "kernel_launch_fork",
      "kernel_launch_spawn",
      "kernel_thread_exit",
    ];
    for (const exportName of requiredAuthorityExports) {
      expect(HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS).toContain(exportName);
    }
  });
});

type TaskAuthorityWorker = ReturnType<
  typeof createCentralizedKernelWorkerTestDouble
>;
type TaskAuthorityChannel = ReturnType<
  TaskAuthorityWorker["testAuthority"][
    "replaceProcessRegistrationForLifecycleTest"
  ]
>[number];

interface TaskAuthorityHarnessOptions {
  readonly pid?: number;
  readonly callbacks?: CentralizedKernelCallbacks;
  readonly kernelExports?: Readonly<Record<string, unknown>>
    | ((kernelMemory: WebAssembly.Memory) => Readonly<Record<string, unknown>>);
  readonly processMemory?: WebAssembly.Memory;
}

interface TaskAuthorityHarness {
  readonly worker: TaskAuthorityWorker;
  readonly kernelMemory: WebAssembly.Memory;
  readonly processMemory: WebAssembly.Memory;
  readonly channel: TaskAuthorityChannel;
  readonly scratchPointer: number;
}

function createTaskAuthorityHarness(
  options: TaskAuthorityHarnessOptions = {},
): TaskAuthorityHarness {
  const pid = options.pid ?? 77;
  const processMemory = options.processMemory
    ?? new WebAssembly.Memory({
      initial: 4,
      maximum: 4,
      shared: true,
    });
  const kernelMemory = new WebAssembly.Memory({
    initial: 2,
    maximum: 2,
  });
  const implementations: Record<string, unknown> = {
    kernel_drain_wakeup_events: vi.fn(() => 0),
    kernel_get_parent_pid: vi.fn(() => -1),
    kernel_get_process_exec_generation: initialProcessExecGeneration(kernelMemory),
    kernel_get_process_exit_signal: vi.fn(() => -1),
    kernel_mark_process_failed: vi.fn(() => 0),
    kernel_set_current_tid: vi.fn(() => 0),
    kernel_trace_syscall: () => undefined,
    ...(typeof options.kernelExports === "function"
      ? options.kernelExports(kernelMemory)
      : options.kernelExports),
  };
  const worker = createCentralizedKernelWorkerTestDouble({
    callbacks: options.callbacks,
  });
  const scratchPointer = installKernelWorkerTestScratch(
    worker,
    kernelMemory,
    128,
    4,
    {
      kernelExports: implementations,
      kernelExportNames: Object.keys(implementations),
    },
  );
  const [channel] =
    worker.testAuthority.replaceProcessRegistrationForLifecycleTest({
      pid,
      memory: processMemory,
      channelOffsets: [WASM_PAGE_SIZE],
    });
  if (channel === undefined) {
    throw new Error("task-authority harness did not register a channel");
  }
  return {
    worker,
    kernelMemory,
    processMemory,
    channel,
    scratchPointer,
  };
}

function writeChannelSyscall(
  channel: TaskAuthorityChannel,
  syscall: number,
  args: readonly number[],
): void {
  Atomics.store(
    channel.i32View,
    CH_STATUS / Int32Array.BYTES_PER_ELEMENT,
    CHANNEL_STATUS_PENDING,
  );
  const view = new DataView(
    channel.memory.buffer,
    channel.channelOffset,
  );
  view.setUint32(CH_SYSCALL, syscall, true);
  for (let index = 0; index < CH_ARGS_COUNT; index++) {
    view.setBigInt64(
      CH_ARGS + index * CH_ARG_SIZE,
      BigInt(args[index] ?? 0),
      true,
    );
  }
}

function expectEntryCause(
  operation: () => unknown,
  expectedMessage: string,
): void {
  let thrown: unknown;
  try {
    operation();
  } catch (error) {
    thrown = error;
  }
  expect(thrown).toBeInstanceOf(Error);
  const cause = (thrown as { cause?: unknown }).cause;
  expect(cause).toBeInstanceOf(Error);
  expect((cause as Error).message).toContain(expectedMessage);
}
