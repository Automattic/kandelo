import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";

import {
  type CentralizedKernelCallbacks,
  createCentralizedKernelWorkerTestDouble,
  type ResolvedSpawnProgram,
} from "../src/kernel-worker";
import { WASM_PAGE_SIZE } from "../src/constants";
import { ProcessMemoryCreatorGate } from "../src/process-memory-creator-gate";
import {
  ABI_SYSCALLS,
  ABI_VERSION,
  CHANNEL_STATUS_PENDING,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_STATUS,
  CH_SYSCALL,
  HOST_INTERCEPTED_SYSCALLS,
} from "../src/generated/abi";
import { preparedExecExports } from "./support/prepared-exec-exports";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const authoritativeB = new Uint8Array(
  readFileSync(join(repoRoot, "examples/hello.wasm")),
);

describe("posix_spawn credential/action/target order", () => {
  it("commits child-state target B after the one reserve/action transaction", async () => {
    const order: string[] = [];
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    const spawnProcess = vi.fn(() => {
      order.push("reserve-resetids-attrs-actions");
      return 100;
    });
    const prepareTarget = vi.fn(() => {
      order.push("prepare-B");
      return 31;
    });
    const commitTarget = vi.fn(() => {
      order.push("commit-B");
      return 0;
    });
    const onSpawn = vi.fn(async (
      _parentPid: number,
      _childPid: number,
      program: ResolvedSpawnProgram,
    ) => {
      order.push("launch-B");
      expect(new Uint8Array(program.programBytes)).toEqual(authoritativeB);
      return 0;
    });
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onSpawn },
      kernelExports: {
        ...preparedSpawnExports({
          kernelMemory,
          targetBytes: authoritativeB,
          spawnProcess,
          commitTarget,
        }),
        kernel_exec_request_resolve: prepareTarget,
      },
    });

    harness.dispatch("relative-child");
    // Under a loaded run the launch can outlast a fixed number of turns.
    await vi.waitFor(() => expect(onSpawn).toHaveBeenCalled(), { timeout: 5_000 });
    await harness.completed;

    expect(spawnProcess).toHaveBeenCalledOnce();
    expect(prepareTarget).toHaveBeenCalledOnce();
    expect(commitTarget).toHaveBeenCalledExactlyOnceWith(7, 100, 31);
    expect(onSpawn).toHaveBeenCalledOnce();
    expect(order).toEqual([
      "reserve-resetids-attrs-actions",
      "prepare-B",
      "commit-B",
      "launch-B",
    ]);
  });

  it("cancels the exact target and retires the pending child once on final read failure", async () => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    const cancelTarget = vi.fn(() => 0);
    const removeProcess = vi.fn(() => 0);
    const commitTarget = vi.fn(() => 0);
    const onSpawn = vi.fn(async () => 0);
    const exports = preparedSpawnExports({
      kernelMemory,
      targetBytes: authoritativeB,
      spawnProcess: vi.fn(() => 100),
      commitTarget,
    });
    exports.kernel_exec_target_read = vi.fn(() => -5);
    exports.kernel_exec_target_cancel = cancelTarget;
    exports.kernel_remove_process = removeProcess;
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onSpawn },
      kernelExports: exports,
    });

    harness.dispatch("relative-child");
    await harness.completed;

    expect(cancelTarget).toHaveBeenCalledExactlyOnceWith(100, 31);
    expect(removeProcess).toHaveBeenCalledExactlyOnceWith(100);
    expect(commitTarget).not.toHaveBeenCalled();
    expect(onSpawn).not.toHaveBeenCalled();
    expect(harness.completeChannel).toHaveBeenCalledWith(
      harness.channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      harness.origArgs,
      undefined,
      -1,
      5,
    );
  });

  it("preserves a child signaled during final-target work as a waitable zombie", async () => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    const removeProcess = vi.fn(() => 0);
    const onExit = vi.fn();
    const onSpawn = vi.fn(async () => 0);
    const commitTarget = vi.fn(() => 0);
    const exports = preparedSpawnExports({
      kernelMemory,
      targetBytes: authoritativeB,
      spawnProcess: vi.fn(() => 100),
      commitTarget,
    });
    const targetSize = BigInt(authoritativeB.byteLength);
    exports.kernel_exec_target_size = vi.fn()
      .mockReturnValueOnce(targetSize)
      .mockReturnValue(-22n);
    exports.kernel_exec_target_cancel = vi.fn(() => -22);
    exports.kernel_publish_spawn_child = vi.fn(() => 15);
    exports.kernel_get_process_exit_signal = vi.fn((pid: number) =>
      pid === 100 ? 15 : -1
    );
    exports.kernel_get_process_exit_published = vi.fn(() => 0);
    // The kernel announces the exit (SIGCHLD) itself; the host then routes
    // the pending signal to the parent's host-owned waits, which asks the
    // kernel for the target thread. The parent has none here.
    exports.kernel_pick_signal_target_tid = vi.fn(() => 0);
    exports.kernel_remove_process = removeProcess;
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onExit, onSpawn },
      kernelExports: exports,
    });

    harness.dispatch("relative-child");
    await harness.completed;

    expect(onSpawn).not.toHaveBeenCalled();
    expect(commitTarget).not.toHaveBeenCalled();
    expect(removeProcess).not.toHaveBeenCalled();
    expect(onExit).toHaveBeenCalledExactlyOnceWith(100, 143);
    expect(harness.completeChannel).toHaveBeenCalledWith(
      harness.channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      harness.origArgs,
      undefined,
      0,
      0,
    );
  });

  it("rolls back an ordinary commit ESRCH while the child remains live", async () => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    const removeProcess = vi.fn(() => 0);
    const onExit = vi.fn();
    const onSpawn = vi.fn(async () => 0);
    const exports = preparedSpawnExports({
      kernelMemory,
      targetBytes: authoritativeB,
      spawnProcess: vi.fn(() => 100),
      commitTarget: vi.fn(() => -3),
    });
    exports.kernel_get_process_exit_signal = vi.fn(() => -1);
    exports.kernel_remove_process = removeProcess;
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onExit, onSpawn },
      kernelExports: exports,
    });

    harness.dispatch("relative-child");
    // Compilation runs asynchronously; completion, not a guessed number of
    // event-loop turns, proves that commit failure and rollback have finished.
    await harness.completed;

    expect(onSpawn).not.toHaveBeenCalled();
    expect(onExit).not.toHaveBeenCalled();
    expect(removeProcess).toHaveBeenCalledExactlyOnceWith(100);
    expect(harness.completeChannel).toHaveBeenCalledWith(
      harness.channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      harness.origArgs,
      undefined,
      -1,
      3,
    );
  });

  it("reports an absent child without issuing a second numeric removal", async () => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    const removeProcess = vi.fn(() => 0);
    const onSpawn = vi.fn(async () => 0);
    const exports = preparedSpawnExports({
      kernelMemory,
      targetBytes: authoritativeB,
      spawnProcess: vi.fn(() => 100),
      commitTarget: vi.fn(() => -3),
    });
    exports.kernel_get_process_exit_signal = vi.fn(() => -3);
    exports.kernel_publish_spawn_child = vi.fn(() => -3);
    exports.kernel_remove_process = removeProcess;
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onSpawn },
      kernelExports: exports,
    });

    harness.dispatch("relative-child");
    // Observe completion, not a guessed number of event-loop turns: the real
    // detached Wasm compiler may settle later when the full suite is busy.
    await harness.completed;

    expect(onSpawn).not.toHaveBeenCalled();
    expect(exports.kernel_publish_spawn_child).toHaveBeenCalledExactlyOnceWith(
      7,
      100,
    );
    expect(removeProcess).not.toHaveBeenCalled();
    expect(harness.completeChannel).toHaveBeenCalledWith(
      harness.channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      harness.origArgs,
      undefined,
      -1,
      3,
    );
  });

  it("does not remove an absent child after the parent channel retires", async () => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    let childSignal = -1;
    let finishLaunch!: (result: number) => void;
    const removeProcess = vi.fn(() => 0);
    const onSpawn = vi.fn(() => new Promise<number>((resolve) => {
      finishLaunch = resolve;
    }));
    const exports = preparedSpawnExports({
      kernelMemory,
      targetBytes: authoritativeB,
      spawnProcess: vi.fn(() => 100),
      commitTarget: vi.fn(() => 0),
    });
    const getProcessExitSignal = vi.fn((pid: number) =>
      pid === 100 ? childSignal : -1
    );
    exports.kernel_get_process_exit_signal = getProcessExitSignal;
    exports.kernel_remove_process = removeProcess;
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onSpawn },
      kernelExports: exports,
    });

    harness.dispatch("relative-child");
    await vi.waitFor(() => expect(onSpawn).toHaveBeenCalledOnce());

    childSignal = -3;
    harness.retireParentChannel();
    getProcessExitSignal.mockClear();
    finishLaunch(0);
    await vi.waitFor(() => expect(getProcessExitSignal).toHaveBeenCalledWith(100));

    expect(exports.kernel_publish_spawn_child).not.toHaveBeenCalled();
    expect(getProcessExitSignal).toHaveBeenCalledWith(100);
    expect(removeProcess).not.toHaveBeenCalled();
  });

  it("removes a live hidden child once after the parent channel retires", async () => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    let finishLaunch!: (result: number) => void;
    const removeProcess = vi.fn(() => 0);
    const onSpawn = vi.fn(() => new Promise<number>((resolve) => {
      finishLaunch = resolve;
    }));
    const exports = preparedSpawnExports({
      kernelMemory,
      targetBytes: authoritativeB,
      spawnProcess: vi.fn(() => 100),
      commitTarget: vi.fn(() => 0),
    });
    exports.kernel_remove_process = removeProcess;
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onSpawn },
      kernelExports: exports,
    });

    harness.dispatch("relative-child");
    await vi.waitFor(() => expect(onSpawn).toHaveBeenCalledOnce());

    harness.retireParentChannel();
    finishLaunch(0);
    await vi.waitFor(() => expect(removeProcess).toHaveBeenCalledExactlyOnceWith(100));

    expect(exports.kernel_publish_spawn_child).not.toHaveBeenCalled();
    expect(removeProcess).toHaveBeenCalledExactlyOnceWith(100);
  });

  it.each([false, true])("notifies completed spawn rollback after the parent retires (rejected launch: %s)", async reject => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    let finishLaunch!: (result: number) => void;
    let rejectLaunch!: (error: Error) => void;
    const onSpawn = vi.fn(() => new Promise<number>((resolve, fail) => {
      finishLaunch = resolve;
      rejectLaunch = fail;
    }));
    const removeProcess = vi.fn(() => 0);
    const rolledBack = vi.fn((pid: number) => {
      expect(removeProcess).toHaveBeenCalledExactlyOnceWith(pid);
    });
    const exports = preparedSpawnExports({
      kernelMemory,
      targetBytes: authoritativeB,
      spawnProcess: vi.fn(() => 100),
      commitTarget: vi.fn(() => 0),
    });
    exports.kernel_remove_process = removeProcess;
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onSpawn, onChildLaunchRolledBack: rolledBack },
      kernelExports: exports,
    });
    harness.dispatch("relative-child");
    await vi.waitFor(() => expect(onSpawn).toHaveBeenCalledOnce());
    harness.retireParentChannel();
    const diagnostic = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      if (reject) rejectLaunch(new Error("injected child Worker launch failure"));
      else finishLaunch(-12);
      await vi.waitFor(() => expect(rolledBack).toHaveBeenCalledExactlyOnceWith(100));
      expect(harness.completeChannel).not.toHaveBeenCalled();
    } finally {
      diagnostic.mockRestore();
    }
  });

  it("removes the still-owned pending child when its bound parent is absent", async () => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    const removeProcess = vi.fn(() => 0);
    const onSpawn = vi.fn(async () => 0);
    const exports = preparedSpawnExports({
      kernelMemory,
      targetBytes: authoritativeB,
      spawnProcess: vi.fn(() => 100),
      commitTarget: vi.fn(() => -3),
    });
    exports.kernel_get_process_exit_signal = vi.fn(() => -3);
    exports.kernel_publish_spawn_child = vi.fn(() => -10);
    exports.kernel_remove_process = removeProcess;
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onSpawn },
      kernelExports: exports,
    });

    harness.dispatch("relative-child");
    await harness.completed;

    expect(onSpawn).not.toHaveBeenCalled();
    expect(exports.kernel_publish_spawn_child).toHaveBeenCalledExactlyOnceWith(
      7,
      100,
    );
    expect(removeProcess).toHaveBeenCalledExactlyOnceWith(100);
    expect(harness.completeChannel).toHaveBeenCalledWith(
      harness.channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      harness.origArgs,
      undefined,
      -1,
      10,
    );
  });

  // A machine switch closes the old kernel Worker's process-creator admission
  // while its guests may still call posix_spawn. That refusal is expected
  // teardown, as for fork and clone; any other launch failure, including one
  // that copies its message, must still be reported.
  it.each([
    ["admission closed by destroy", true],
    ["error copying the refusal message", false],
  ] as const)("rolls back a spawn refused by %s, logging only real failures", async (_name, closedByGate) => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    const gate = new ProcessMemoryCreatorGate();
    await gate.closeAndWait();
    const onSpawn = vi.fn((): Promise<number> => closedByGate
      ? gate.run("a posix_spawn process Worker", async () => 0)
      : Promise.reject(new Error("kernel worker is being destroyed; cannot start a posix_spawn process Worker")));
    const removeProcess = vi.fn(() => 0);
    const exports = preparedSpawnExports({
      kernelMemory,
      targetBytes: authoritativeB,
      spawnProcess: vi.fn(() => 100),
      commitTarget: vi.fn(() => 0),
    });
    exports.kernel_remove_process = removeProcess;
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onSpawn },
      kernelExports: exports,
    });
    const diagnostic = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      harness.dispatch("relative-child");
      await harness.completed;

      expect(onSpawn).toHaveBeenCalledOnce();
      expect(removeProcess).toHaveBeenCalledExactlyOnceWith(100);
      expect(exports.kernel_publish_spawn_child).not.toHaveBeenCalled();
      expect(harness.completeChannel).toHaveBeenCalledWith(
        harness.channel,
        HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
        harness.origArgs,
        undefined,
        -1,
        5,
      );
      if (closedByGate) {
        expect(diagnostic).not.toHaveBeenCalled();
      } else {
        expect(diagnostic).toHaveBeenCalledExactlyOnceWith(
          "[kernel] spawn error for parent 7:",
          expect.objectContaining({ message: expect.stringContaining("being destroyed") }),
        );
      }
    } finally {
      diagnostic.mockRestore();
    }
  });
});

function preparedSpawnExports(options: {
  kernelMemory: WebAssembly.Memory;
  targetBytes: Uint8Array;
  spawnProcess: ReturnType<typeof vi.fn>;
  commitTarget: ReturnType<typeof vi.fn>;
}): Record<string, any> {
  return {
    ...preparedExecExports(options.kernelMemory, options.targetBytes),
    kernel_spawn_process: options.spawnProcess,
    kernel_publish_spawn_child: vi.fn(() => -1),
    kernel_spawn_exec_commit: options.commitTarget,
    kernel_remove_process: vi.fn(() => 0),
    kernel_process_secure_exec: vi.fn(() => 0),
  };
}

function createSpawnHarness(options: {
  kernelMemory: WebAssembly.Memory;
  callbacks: CentralizedKernelCallbacks;
  kernelExports: Record<string, any>;
}) {
  const processMemory = new WebAssembly.Memory({
    initial: 4,
    maximum: 4,
    shared: true,
  });
  let resolveCompleted!: () => void;
  const completed = new Promise<void>((resolve) => { resolveCompleted = resolve; });
  // A sibling wait can complete while spawn is still unpublished. Only the
  // parent's spawn result is a completion barrier for that transaction.
  const completeChannel = vi.fn((...args: unknown[]) => {
    if (args[0] === channel && args[1] === HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN) {
      resolveCompleted();
    }
  });
  const worker = createCentralizedKernelWorkerTestDouble({
    callbacks: options.callbacks,
  });
  let parentChannelActive = true;
  Reflect.set(worker, "kernelAbiVersion", ABI_VERSION);
  installKernelWorkerTestScratch(worker, options.kernelMemory, 4096, 4, {
    kernelExports: {
      kernel_drain_wakeup_events: vi.fn(() => 0),
      kernel_get_parent_pid: vi.fn(() => -1),
      kernel_get_process_exit_signal: vi.fn(() => -1),
      kernel_process_secure_exec: vi.fn(() => 0),
      kernel_mark_process_failed: vi.fn(() => 0),
      kernel_set_current_tid: vi.fn(() => 0),
      ...options.kernelExports,
    },
  });
  const [channel, siblingWaitChannel] =
    worker.testAuthority.replaceProcessRegistrationForLifecycleTest({
      pid: 7,
      memory: processMemory,
      channelOffsets: [WASM_PAGE_SIZE, 2 * WASM_PAGE_SIZE],
    });
  if (!channel || !siblingWaitChannel) {
    throw new Error("spawn harness did not register both parent channels");
  }
  Atomics.store(
    new Int32Array(processMemory.buffer, channel.channelOffset),
    CH_STATUS / Int32Array.BYTES_PER_ELEMENT,
    CHANNEL_STATUS_PENDING,
  );
  worker.testAuthority.configureScratchBoundaryHooksForTest({
    completeChannel,
    isRegisteredChannel: (candidate) =>
      candidate.pid !== 7 || parentChannelActive,
  });
  const origArgs = [0, 0, 0x200, 1, 0, 0];
  return {
    channel,
    completeChannel,
    completed,
    origArgs,
    siblingWaitChannel,
    retireParentChannel(): void {
      parentChannelActive = false;
    },
    dispatch(authorityPath: string): void {
      const path = new TextEncoder().encode(authorityPath);
      new Uint8Array(processMemory.buffer).set(path, 0x100);
      origArgs[0] = 0x100;
      origArgs[1] = path.byteLength;
      worker.testAuthority.dispatchSpawnForTest(channel, origArgs);
    },
  };
}
