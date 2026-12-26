import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";

import {
  type CentralizedKernelCallbacks,
  createCentralizedKernelWorkerTestDouble,
  CAPTURED_STDIO,
} from "../src/kernel-worker";
import { KernelReentrantEntryError } from "../src/kernel-entry-gate";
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
  ABI_VERSION,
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
const UNTRACKED_THREAD_CHANNEL_OFFSET = 2 * WASM_PAGE_SIZE;

describe("kernel task-ID authority", () => {
  it("does not substitute the process leader for a pthread missing its TID mapping", () => {
    const parentPid = 77;
    const launchFork = vi.fn();
    const launchSpawn = vi.fn();
    const forkHarness = createTaskAuthorityHarness({
      pid: parentPid,
      kernelExports: { kernel_launch_fork: launchFork },
    });
    const expected =
      `No kernel-validated TID for non-main channel ${UNTRACKED_THREAD_CHANNEL_OFFSET} ` +
      `of process ${parentPid}`;

    expectEntryCause(
      () =>
        forkHarness.worker.testAuthority
          .dispatchUntrackedForkForTaskAuthorityTest(
            parentPid,
            forkHarness.channel,
            UNTRACKED_THREAD_CHANNEL_OFFSET,
            [0],
          ),
      expected,
    );
    expect(launchFork).not.toHaveBeenCalled();

    const spawnHarness = createTaskAuthorityHarness({
      pid: parentPid,
      kernelExports: { kernel_launch_spawn: launchSpawn },
    });
    const spawnThread = untrackedThreadChannel(
      parentPid,
      spawnHarness.processMemory,
    );
    expectEntryCause(
      () =>
        spawnHarness.worker.testAuthority
          .dispatchSpawnForTest(
            spawnThread,
            [0, 0, 0, 0, 0, 0],
          ),
      expected,
    );
    expect(launchSpawn).not.toHaveBeenCalled();
  });

  it("does not let an untracked pthread replace the leader's program image", () => {
    const pid = 77;
    const pathPtr = 16;
    const launch = vi.fn();
    const execHarness = createTaskAuthorityHarness({
      pid,
      kernelExports: { kernel_launch_exec: launch },
    });
    new Uint8Array(execHarness.processMemory.buffer).set(
      new TextEncoder().encode("/bin/program\0"),
      pathPtr,
    );
    const expected =
      `No kernel-validated TID for non-main channel ${UNTRACKED_THREAD_CHANNEL_OFFSET} ` +
      `of process ${pid}`;

    expectEntryCause(
      () =>
        execHarness.worker.testAuthority
          .dispatchUntrackedExecForTaskAuthorityTest(
            pid,
            execHarness.channel,
            UNTRACKED_THREAD_CHANNEL_OFFSET,
            [pathPtr, 0, 0],
          ),
      expected,
    );

    const execveatHarness = createTaskAuthorityHarness({
      pid,
      kernelExports: { kernel_launch_exec: launch },
    });
    new Uint8Array(execveatHarness.processMemory.buffer).set(
      new TextEncoder().encode("/bin/program\0"),
      pathPtr,
    );
    expectEntryCause(
      () =>
        execveatHarness.worker.testAuthority
          .dispatchUntrackedExecveatForTaskAuthorityTest(
            pid,
            execveatHarness.channel,
            UNTRACKED_THREAD_CHANNEL_OFFSET,
            [-100, pathPtr, 0, 0, 0],
          ),
      expected,
    );
    expect(launch).not.toHaveBeenCalled();
  });

  it("returns the kernel-assigned PID for top-level process creation", () => {
    const createProcess = vi.fn(() => 912);
    const harness = createTaskAuthorityHarness({
      kernelExports: {
        kernel_create_process_with_stdio: createProcess,
      },
    });

    expect(harness.worker.createProcess(CAPTURED_STDIO)).toBe(912);
    expect(createProcess).toHaveBeenCalledWith(0, 0, 0);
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

  it.each(untrackedTaskAuthorityOperations)(
    "does not enqueue reentrant $name test dispatch",
    async ({ args, invoke }) => {
      const callerRead = vi.fn();
      let nestedError: unknown;
      let invokeNested = (): void => {
        throw new Error("nested test dispatch was not installed");
      };
      const createProcess = vi.fn(() => {
        try {
          invokeNested();
        } catch (error) {
          nestedError = error;
        }
        return 912;
      });
      const harness = createTaskAuthorityHarness({
        kernelExports: {
          kernel_create_process_with_stdio: createProcess,
        },
      });
      const hostileRegistrationWitness = new Proxy(
        harness.channel,
        {
          get(target, property, receiver) {
            callerRead(`channel:${String(property)}`);
            return Reflect.get(target, property, receiver);
          },
        },
      );
      const hostileArgs = new Proxy([...args], {
        get(target, property, receiver) {
          callerRead(`args:${String(property)}`);
          return Reflect.get(target, property, receiver);
        },
      });
      invokeNested = () =>
        invoke(
          harness.worker,
          77,
          hostileRegistrationWitness,
          UNTRACKED_THREAD_CHANNEL_OFFSET,
          hostileArgs,
        );

      expect(harness.worker.createProcess(CAPTURED_STDIO)).toBe(912);
      expect(nestedError).toBeInstanceOf(KernelReentrantEntryError);
      expect(callerRead).not.toHaveBeenCalled();
      await drainTaskAuthorityGate();
      expect(callerRead).not.toHaveBeenCalled();
      expect(createProcess).toHaveBeenCalledOnce();
    },
  );

  it.each(untrackedTaskAuthorityOperations)(
    "rejects a cross-generation channel for $name test dispatch",
    async ({ args, invoke }) => {
      const launch = vi.fn();
      const createProcess = vi.fn(() => 912);
      const harness = createTaskAuthorityHarness({
        kernelExports: {
          kernel_launch_exec: launch,
          kernel_launch_fork: launch,
          kernel_create_process_with_stdio: createProcess,
        },
      });
      const staleRegistrationWitness = harness.channel;
      const replacementMemory = new WebAssembly.Memory({
        initial: 4,
        maximum: 4,
        shared: true,
      });
      harness.worker.testAuthority
        .replaceProcessRegistrationForLifecycleTest({
          pid: 77,
          memory: replacementMemory,
          channelOffsets: [WASM_PAGE_SIZE],
        });

      expect(() =>
        invoke(
          harness.worker,
          77,
          staleRegistrationWitness,
          UNTRACKED_THREAD_CHANNEL_OFFSET,
          [...args],
        )
      ).toThrow(/current process Memory generation/);
      expect(launch).not.toHaveBeenCalled();
      expect(harness.completeChannel).not.toHaveBeenCalled();
      await drainTaskAuthorityGate();
      expect(harness.worker.createProcess(CAPTURED_STDIO)).toBe(912);
      expect(createProcess).toHaveBeenCalledOnce();
    },
  );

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
    expect(launcher).toContain("kernel.createProcess(");
    expect(nodeEntry).not.toMatch(/next(?:Child|Spawn)Pid/);
    expect(browserEntry).not.toMatch(/next(?:Child|Spawn)Pid/);
    expect(launcher).not.toMatch(/next(?:Child|Spawn)Pid/);
    expect(spawnMessage).toBeDefined();
    expect(spawnMessage).not.toMatch(/\bpid\??:/);
  });

  it("requires every kernel child-allocation path in the host adapter ABI", () => {
    const requiredAuthorityExports = [
      "kernel_launch_exec",
      "kernel_launch_first",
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

interface UntrackedTaskAuthorityOperation {
  readonly name: string;
  readonly args: readonly number[];
  readonly invoke: (
    worker: TaskAuthorityWorker,
    pid: number,
    registrationWitness: TaskAuthorityChannel,
    channelOffset: number,
    args: number[],
  ) => void;
}

const untrackedTaskAuthorityOperations:
  readonly UntrackedTaskAuthorityOperation[] = [
    {
      name: "fork",
      args: [0],
      invoke: (
        worker,
        pid,
        registrationWitness,
        channelOffset,
        args,
      ) =>
        worker.testAuthority.dispatchUntrackedForkForTaskAuthorityTest(
          pid,
          registrationWitness,
          channelOffset,
          args,
        ),
    },
    {
      name: "exec",
      args: [16, 0, 0],
      invoke: (
        worker,
        pid,
        registrationWitness,
        channelOffset,
        args,
      ) =>
        worker.testAuthority.dispatchUntrackedExecForTaskAuthorityTest(
          pid,
          registrationWitness,
          channelOffset,
          args,
        ),
    },
    {
      name: "execveat",
      args: [-100, 16, 0, 0, 0],
      invoke: (
        worker,
        pid,
        registrationWitness,
        channelOffset,
        args,
      ) =>
        worker.testAuthority.dispatchUntrackedExecveatForTaskAuthorityTest(
          pid,
          registrationWitness,
          channelOffset,
          args,
        ),
    },
  ];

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
  readonly completeChannel: ReturnType<typeof vi.fn>;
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
  Reflect.set(worker, "kernelAbiVersion", ABI_VERSION);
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
  const completeChannel = vi.fn();
  worker.testAuthority.configureScratchBoundaryHooksForTest({
    completeChannel,
  });
  return {
    worker,
    kernelMemory,
    processMemory,
    channel,
    completeChannel,
    scratchPointer,
  };
}

function untrackedThreadChannel(
  pid: number,
  memory: WebAssembly.Memory,
): TaskAuthorityChannel {
  const channelOffset = UNTRACKED_THREAD_CHANNEL_OFFSET;
  return {
    source: memory,
    pid,
    memory,
    channelOffset,
    i32View: new Int32Array(memory.buffer, channelOffset),
    consecutiveSyscalls: 0,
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

async function drainTaskAuthorityGate(): Promise<void> {
  for (let turn = 0; turn < 24; turn++) {
    await Promise.resolve();
  }
}
