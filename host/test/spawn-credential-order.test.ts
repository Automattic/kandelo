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
  type ProcessMetadataEntry,
  processMetadataBytes,
} from "../src/process-metadata-entry";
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
      kernelExports: preparedSpawnExports({
        kernelMemory,
        targetBytes: authoritativeB,
        spawnProcess,
        prepareTarget,
        commitTarget,
      }),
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
      prepareTarget: vi.fn(() => 41),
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

    expect(cancelTarget).toHaveBeenCalledExactlyOnceWith(100, 41);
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

  it("parses an authoritative shebang from the original spawn argv exactly once", async () => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 4 });
    const interpreter = "/bin/interpreter";
    const shebangArg = Uint8Array.of(45, 45, 0xff);
    const originalArg = Uint8Array.of(0xfe, 97);
    const scriptBytes = Uint8Array.of(
      ...processMetadataBytes(`#!${interpreter} `),
      ...shebangArg,
      10,
    );
    const prepareTarget = vi.fn((
      _parentPid: number,
      _childPid: number,
      _pathPtr: number,
      _pathLen: number,
    ) => prepareTarget.mock.calls.length === 1 ? 31 : 32);
    const cancelTarget = vi.fn(() => 0);
    const commitTarget = vi.fn(() => 0);
    let launchedArgv: ResolvedSpawnProgram["argv"] | undefined;
    const onSpawn = vi.fn(async (
      _parentPid: number,
      _childPid: number,
      program: ResolvedSpawnProgram,
    ) => {
      launchedArgv = program.argv;
      return 0;
    });
    const exports = preparedSpawnExports({
      kernelMemory,
      targetBytes: authoritativeB,
      spawnProcess: vi.fn(() => 100),
      prepareTarget,
      commitTarget,
    });
    const bytesForTarget = (target: number): Uint8Array =>
      target === 31 ? scriptBytes : authoritativeB;
    exports.kernel_exec_target_size = vi.fn((
      _ownerPid: number,
      target: number,
    ) => BigInt(bytesForTarget(target).byteLength));
    exports.kernel_exec_target_read = vi.fn((
      _ownerPid: number,
      target: number,
      offsetLo: number,
      offsetHi: number,
      destination: number,
      capacity: number,
    ) => {
      const bytes = bytesForTarget(target);
      const offset = Number(
        (BigInt(offsetHi >>> 0) << 32n) | BigInt(offsetLo >>> 0),
      );
      const count = Math.min(capacity, bytes.byteLength - offset);
      new Uint8Array(kernelMemory.buffer, destination, count).set(
        bytes.subarray(offset, offset + count),
      );
      return count;
    });
    exports.kernel_exec_target_cancel = cancelTarget;
    // The kernel decides target 31 is the script and 32 its interpreter.
    exports.kernel_exec_target_admit = vi.fn((
      _ownerPid: number,
      target: number,
      _abi: number,
      out: number,
    ) => {
      if (target !== 31) {
        new Uint8Array(kernelMemory.buffer)[out] = 0;
        return 1;
      }
      const interpreterBytes = processMetadataBytes(interpreter);
      const view = new DataView(kernelMemory.buffer, out);
      view.setUint8(0, 1);
      view.setUint8(1, 1);
      view.setUint32(2, interpreterBytes.byteLength, true);
      view.setUint32(6, shebangArg.byteLength, true);
      const memoryBytes = new Uint8Array(kernelMemory.buffer);
      memoryBytes.set(interpreterBytes, out + 10);
      memoryBytes.set(shebangArg, out + 10 + interpreterBytes.byteLength);
      return 10 + interpreterBytes.byteLength + shebangArg.byteLength;
    });
    const harness = createSpawnHarness({
      kernelMemory,
      callbacks: { onSpawn },
      kernelExports: exports,
    });
    harness.dispatch("relative-script", ["relative-script", originalArg]);
    // This path compiles the interpreter's divergent bytes with the host's
    // asynchronous Wasm compiler, so how many event-loop turns it needs
    // depends on the machine's load. Wait for the launch it ends in, then
    // settle the transaction, instead of counting turns.
    await vi.waitFor(() => expect(onSpawn).toHaveBeenCalled(), {
      timeout: 10_000,
    });
    await harness.completed;

    expect(prepareTarget).toHaveBeenCalledTimes(2);
    expect(cancelTarget).toHaveBeenCalledExactlyOnceWith(100, 31);
    expect(commitTarget).toHaveBeenCalledExactlyOnceWith(7, 100, 32);
    expect(onSpawn).toHaveBeenCalledOnce();
    expect(launchedArgv).toEqual([
      interpreter,
      shebangArg,
      "/after-actions/relative-script",
      originalArg,
    ]);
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
      prepareTarget: vi.fn(() => 31),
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
      prepareTarget: vi.fn(() => 31),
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
      prepareTarget: vi.fn(() => 31),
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
      prepareTarget: vi.fn(() => 31),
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
      prepareTarget: vi.fn(() => 31),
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
      prepareTarget: vi.fn(() => 31),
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
      prepareTarget: vi.fn(() => 31),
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
      prepareTarget: vi.fn(() => 31),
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
  prepareTarget: ReturnType<typeof vi.fn>;
  commitTarget: ReturnType<typeof vi.fn>;
}): Record<string, any> {
  const cwd = new TextEncoder().encode("/after-actions");
  return {
    kernel_spawn_process: options.spawnProcess,
    kernel_spawn_exec_target_prepare: options.prepareTarget,
    kernel_exec_target_size: vi.fn(() => BigInt(options.targetBytes.byteLength)),
    kernel_exec_target_read: vi.fn((
      _ownerPid: number,
      _target: number,
      offsetLo: number,
      offsetHi: number,
      destination: number,
      capacity: number,
    ) => {
      const offset = Number(
        (BigInt(offsetHi >>> 0) << 32n) | BigInt(offsetLo >>> 0),
      );
      const count = Math.min(capacity, options.targetBytes.byteLength - offset);
      new Uint8Array(options.kernelMemory.buffer, destination, count).set(
        options.targetBytes.subarray(offset, offset + count),
      );
      return count;
    }),
    kernel_exec_target_cancel: vi.fn(() => 0),
    kernel_exec_target_admit: vi.fn((_pid: number, _target: number, _abi: number, out: number) => {
      new Uint8Array(options.kernelMemory.buffer)[out] = 0;
      return 1;
    }),
    kernel_publish_spawn_child: vi.fn(() => -1),
    // The kernel's launch decisions: no memory group, the ordinary backend.
    kernel_memory_group_launch_target: vi.fn(() => 0n),
    kernel_exec_target_backend: vi.fn(() => 0),
    kernel_spawn_exec_commit: options.commitTarget,
    kernel_get_cwd: vi.fn((_pid: number, destination: number, capacity: number) => {
      if (capacity < cwd.byteLength) return -34;
      new Uint8Array(options.kernelMemory.buffer, destination, cwd.byteLength).set(cwd);
      return cwd.byteLength;
    }),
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
  const metadata: ProcessMetadataEntry[][] = [[], []];
  Reflect.set(worker, "kernelAbiVersion", ABI_VERSION);
  installKernelWorkerTestScratch(worker, options.kernelMemory, 4096, 4, {
    kernelExports: {
      kernel_drain_wakeup_events: vi.fn(() => 0),
      kernel_get_parent_pid: vi.fn(() => -1),
      kernel_get_process_exit_signal: vi.fn(() => -1),
      kernel_process_secure_exec: vi.fn(() => 0),
      kernel_mark_process_signaled: vi.fn(() => 0),
      kernel_set_current_tid: vi.fn(() => 0),
      // The child's argv (kind 0) and environment (kind 1) as the kernel
      // decoded them from the request.
      kernel_process_metadata_read: vi.fn((
        _pid: number,
        kind: number,
        index: number,
        out: number,
      ) => {
        const entry = metadata[kind]?.[index];
        if (entry === undefined) return -22;
        const bytes = processMetadataBytes(entry);
        new Uint8Array(options.kernelMemory.buffer).set(bytes, out);
        return bytes.byteLength;
      }),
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
    dispatch(authorityPath: string, argv: ProcessMetadataEntry[] = [authorityPath]): void {
      const path = new TextEncoder().encode(authorityPath);
      new Uint8Array(processMemory.buffer).set(path, 0x100);
      origArgs[0] = 0x100;
      origArgs[1] = path.byteLength;
      metadata[0] = argv;
      worker.testAuthority.dispatchSpawnForTest(channel, origArgs);
    },
  };
}
