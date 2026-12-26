import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { privateProgramBytes, type ProgramBytes } from "../src/program-bytes";
import { groupMemoryLayout } from './support/group-memory-layout';
import { processDataView } from "../src/process-memory-views";
import type { ProcessMetadataEntry } from "../src/process-metadata-entry";
import { readFileSync } from "node:fs";
import { afterAll, describe, expect, it, vi } from "vitest";
import {
  awaitContent,
  copyPreparedExecTarget,
  prepareProgram,
  prepareSdkGroupImage,
  type PreparedExecKernel,
  type ProgramPreparation,
} from "../src/exec-target";
import {
  createCentralizedKernelWorkerTestDouble,
  CentralizedKernelWorker,
  isCurrentProcessGeneration,

} from "../src/kernel-worker";
import {
  ABI_SYSCALLS,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_PENDING,
  CH_ARG_SIZE,
  CH_ARGS,
  CH_DATA,
  CH_DATA_SIZE,
  CH_ERRNO,
  CH_RETURN,
  CH_SIG_HANDLER,
  CH_SIG_SI_CODE,
  CH_SIG_SIGNUM,
  CH_STATUS,
  CH_TOTAL_SIZE,
  CH_SYSCALL,
  HOST_INTERCEPTED_SYSCALLS,
  ABI_VERSION,
  PROCESS_STARTUP_MAX_ARGV_COUNT,
  PROCESS_STARTUP_MAX_ENVP_COUNT,
  IMAGE_REQUEST_EXEC_RETIRED,
  PROGRAM_CONTROL,
} from "../src/generated/abi";
import { encodeProgramRecords } from "../src/program-records";
import { EXEC_RETIRE_SIGNAL_CODE } from "../src/worker-protocol";
import { KernelReentrantEntryError } from "../src/kernel-entry-gate";
import { installKernelWorkerTestScratch, registeredMemory, threadExports } from "./kernel-worker-test-scratch";

import { createKernelSharedMappingStub } from "./support/kernel-shared-mapping-stub";
const preparedExecProduct = compileSdkFixture(new URL("../../programs/exec-child.c", import.meta.url), [], { forkInstrument: true });
const preparedExecFixture = new Uint8Array(readFileSync(preparedExecProduct.programPath));
afterAll(() => preparedExecProduct.cleanup());

function groupedExecInput() {
  const task = { group: 7, pid: 7, tid: 7, serial: 1n, generation: 0n };
  const fixture = groupMemoryLayout({ receipt: task, initialPages: 8 });
  const { launch, source } = fixture;
  const ptes = new Uint32Array(launch.envelope.memory.buffer, launch.expectation.root + 64, 16);
  [ptes[0], ptes[7]] = [ptes[7], ptes[0]];
  [ptes[1], ptes[4]] = [ptes[4], ptes[1]];
  return { fixture, source, ptes, memory: launch.envelope.memory };
}

/** What the kernel's module cache does for a launch (`sharedProgramImage`). */
function shareProgramImage(bytes: ProgramBytes): SharedArrayBuffer {
  const image = new SharedArrayBuffer(bytes.byteLength);
  new Uint8Array(image).set(new Uint8Array(bytes));
  return image;
}

describe("exec from an explicit image source", () => {
  it.each([HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE, HOST_INTERCEPTED_SYSCALLS.SYS_EXECVEAT])("refuses an unowned virtual exec transport before launching syscall %i", syscall => {
    const { fixture, source, ptes, memory } = groupedExecInput();
    const channel = { ...createChannel(7, memory, 6 * 65536), source }, launch = vi.fn();
    const worker = createWorker({ processes: new Map([[7, { channels: [channel], memory, source }]]),
      kernelInstance: { exports: { kernel_launch_exec: launch } } });
    const path = 65536 - 2;
    try {
      source.writeBytes(path, Uint8Array.of(47, 120, 0)); ptes[1] &= ~1;
      const view = processDataView(source, channel.channelOffset);
      view.setInt32(CH_STATUS, CHANNEL_STATUS_PENDING, true); view.setUint32(CH_SYSCALL, syscall, true);
      const args = syscall === HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE ? [path, 0, 0] : [-100, path, 0, 0, 0];
      args.forEach((arg, i) => view.setBigInt64(CH_ARGS + i * CH_ARG_SIZE, BigInt(arg), true));
      let failure: unknown;
      try { worker.handleSyscall(channel); } catch (error) { failure = error; }
      expect(failure).toMatchObject({ cause: { message: 'Grouped channel lost its exact platform binding' } });
      expect(launch).not.toHaveBeenCalled();
      expect(view.getUint32(CH_STATUS, true)).toBe(CHANNEL_STATUS_PENDING);
    } finally { fixture.close(); }
  });
});

/** A kernel double whose target 31, for request 5, holds `bytes`. */
function programKernel(
  bytes: Uint8Array,
  overrides: Partial<PreparedExecKernel> = {},
): PreparedExecKernel {
  return {
    execRequestArguments: (pid, request) => {
      expect([pid, request]).toEqual([7, 5]);
      return { name: "/bin/program", argv: ["program"], envp: ["A=B"] };
    },
    execRequestRefusal: () => "",
    execTargetSize: () => BigInt(bytes.byteLength),
    execTargetRead: (_pid, _target, offset, destination) => {
      const rest = bytes.subarray(Number(offset), Number(offset) + destination.byteLength);
      destination.set(rest);
      return rest.byteLength;
    },
    execTargetCancel: vi.fn(() => 0),
    execTargetLayout: (_pid, _target, { maximumPages }) => (
      { ptrWidth: 4, initialPages: 32, maximumPages, channelOffset: 0x1e0000 }
    ),
    ...overrides,
  };
}

function preparation(kernel: PreparedExecKernel, overrides: Partial<ProgramPreparation> = {}): ProgramPreparation {
  return {
    kernel,
    pid: 7,
    request: 5,
    limits: { maximumPages: 1024, threads: 1 },
    shareProgramImage,
    sharedImageOf: () => undefined,
    prepareLibraries: async () => {},
    compileModule: (bytes) => WebAssembly.compile(privateProgramBytes(bytes)),
    ...overrides,
  };
}

describe("a program that the kernel found", () => {
  it.each(["execRequestArguments", "execTargetLayout", "execTargetContentIdentity", "execTargetSize", "execTargetRead"] as const)(
    "is prepared once a busy kernel has time for %s", async (phase) => {
      const kernel = programKernel(preparedExecFixture, { execTargetContentIdentity: () => undefined });
      const run = kernel[phase] as (...args: unknown[]) => unknown;
      let refused = false;
      Object.assign(kernel, { [phase]: (...args: unknown[]) => {
        if (!refused) {
          refused = true;
          throw new KernelReentrantEntryError(`test ${phase}`);
        }
        return run(...args);
      } });
      const program = await prepareProgram(preparation(kernel), 31, false);
      expect(refused).toBe(true);
      expect(program).toMatchObject({ argv: ["program"], envp: ["A=B"], layout: { maximumPages: 1024 } });
      expect(new Uint8Array(program.targetBytes)).toEqual(preparedExecFixture);
    },
  );

  it("is refused with the kernel's errno, or ENOEXEC when it does not compile", async () => {
    const tooLarge = programKernel(preparedExecFixture, { execTargetLayout: () => -12 });
    await expect(prepareProgram(preparation(tooLarge), 31, false)).rejects.toMatchObject({ errno: 12 });
    // A memory group has a memory of its own.
    expect(await prepareProgram(preparation(tooLarge), 31, true)).not.toHaveProperty("layout");
    const broken = preparation(programKernel(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0, 1)));
    await expect(prepareProgram(broken, 31, false)).rejects.toMatchObject({ errno: 8 });
  });

  it("copies a target in short chunks and reports what stops it", async () => {
    const expected = Uint8Array.from([1, 2, 3, 4, 5]);
    const offsets: bigint[] = [];
    const kernel = programKernel(expected, {
      execTargetRead: (_pid, _target, offset, destination) => {
        offsets.push(offset);
        const start = Number(offset);
        const count = Math.min(2, expected.byteLength - start);
        destination.set(expected.subarray(start, start + count));
        return count;
      },
    });
    await expect(copyPreparedExecTarget(kernel, 7, 11)).resolves.toEqual(expected);
    expect(offsets).toEqual([0n, 2n, 4n]);

    for (const [overrides, errno] of [
      [{ execTargetSize: () => BigInt(Number.MAX_SAFE_INTEGER) + 1n }, 27],
      [{ execTargetSize: () => -3n }, 3],
      [{ execTargetRead: () => -26 }, 26],
      [{ execTargetRead: () => 0 }, 5],
      [{ execTargetRead: () => 6 }, 5],
    ] as const) {
      await expect(copyPreparedExecTarget({ ...kernel, ...overrides }, 7, 11))
        .rejects.toMatchObject({ name: "PreparedExecTargetError", errno });
    }
  });

  it("is not copied again while its shared image is still in use", async () => {
    const identity = { kernel: {} as WebAssembly.Instance, version: 5n };
    const image = shareProgramImage(preparedExecFixture.slice().buffer);
    const execTargetRead = vi.fn(() => -5);
    const kernel = programKernel(preparedExecFixture, { execTargetRead, execTargetContentIdentity: () => identity });
    const sharedImageOf = vi.fn(() => image);
    const program = await prepareProgram(preparation(kernel, {
      sharedImageOf, shareProgramImage: (bytes) => bytes as SharedArrayBuffer,
    }), 31, false);
    expect(sharedImageOf).toHaveBeenCalledExactlyOnceWith(identity, preparedExecFixture.byteLength);
    expect(execTargetRead).not.toHaveBeenCalled();
    expect(program.targetBytes).toBe(image);
  });

  it("waits for a storage compaction the kernel asks for, or a moment if nothing is coming", async () => {
    for (const errno of [0, 28]) {
      const kernel = programKernel(preparedExecFixture, { storageCompaction: () => Promise.resolve(errno) });
      expect(await awaitContent(kernel)).toEqual({ onTheWay: true, errno });
    }
    expect(await awaitContent(programKernel(preparedExecFixture))).toEqual({ onTheWay: false, errno: 0 });
  });

  it("gets the build for a memory group bound, if there is one", async () => {
    const image = new Uint8Array([...preparedExecFixture, 0, 1, 0]);
    // Image token, what the kernel says to the binding, the outcome.
    for (const [token, bindResult, outcome, cancelled] of [
      [51, 0, image, [51]],
      [-2, 0, null, []],
      // The kernel's heap cannot hold it, and it gave the image up itself.
      [-12, 0, 12, []],
      [51, -8, 8, [51]],
    ] as const) {
      const kernel = programKernel(image);
      const bind = vi.fn(() => bindResult);
      const bound = prepareSdkGroupImage(kernel, 7, () => token, bind);
      if (typeof outcome === "number") await expect(bound).rejects.toMatchObject({ errno: outcome });
      else expect(await bound).toEqual(outcome);
      expect(vi.mocked(kernel.execTargetCancel).mock.calls).toEqual(cancelled.map((token) => [7, token]));
      expect(bind).toHaveBeenCalledTimes(cancelled.length);
    }
  });
});

const PREPARED = { kind: PROGRAM_CONTROL.facts.prepared, program: PROGRAM_CONTROL.kernel_programs };

/** `kernel_program_report` of a kernel that commits an exec of process 7. */
function replacement(kernelMemory: WebAssembly.Memory) {
  const { prepare, start } = PROGRAM_CONTROL.effects;
  const program = PROGRAM_CONTROL.kernel_programs;
  return (_facts: number, _length: number, out: number) => {
    const effects = encodeProgramRecords([
      { kind: prepare, program, task: 7, a: 31, b: 5 }, { kind: start, program, task: 7, c: 1 },
    ]);
    new Uint8Array(kernelMemory.buffer).set(effects, out);
    return effects.byteLength;
  };
}

describe("exec host-state transition", () => {
  it("retires only the exact pending exec generation without relistening", () => {
    const memory = new WebAssembly.Memory({
      initial: 5,
      maximum: 5,
      shared: true,
    });
    const mainChannel = createChannel(7, memory, 0);
    const threadChannel = createChannel(7, memory, 3 * 65536);
    const main = new DataView(memory.buffer, mainChannel.channelOffset);
    const thread = new DataView(memory.buffer, threadChannel.channelOffset);
    Atomics.store(
      mainChannel.i32View,
      CH_STATUS / 4,
      CHANNEL_STATUS_PENDING,
    );
    Atomics.store(
      threadChannel.i32View,
      CH_STATUS / 4,
      CHANNEL_STATUS_PENDING,
    );
    main.setUint32(CH_SYSCALL, ABI_SYSCALLS.Read, true);
    thread.setUint32(
      CH_SYSCALL,
      HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE,
      true,
    );

    const worker = createWorker({
      processes: new Map([[
        7,
        { pid: 7, execGeneration: 0n, memory, source: memory, channels: [mainChannel, threadChannel] },
      ]]),
    });

    expect(worker.wakeProcessWorkersForExecRetirement(7, memory)).toEqual(
      new Set([0, 3 * 65536]),
    );
    for (const view of [main, thread]) {
      expect(view.getUint32(CH_STATUS, true)).toBe(CHANNEL_STATUS_COMPLETE);
      expect(Number(view.getBigInt64(CH_RETURN, true))).toBe(-1);
      expect(view.getUint32(CH_ERRNO, true)).toBe(4);
      expect(view.getUint32(CH_SIG_SIGNUM, true)).toBe(9);
      expect(view.getUint32(CH_SIG_HANDLER, true)).toBe(0);
      expect(view.getUint32(CH_SIG_SI_CODE, true)).toBe(
        EXEC_RETIRE_SIGNAL_CODE,
      );
    }

    const replacement = new WebAssembly.Memory({
      initial: 5,
      maximum: 5,
      shared: true,
    });
    expect(() =>
      worker.wakeProcessWorkersForExecRetirement(7, replacement)
    ).toThrow("generation changed");
  });

  it("rejects an async continuation from a replaced process generation", () => {
    const oldMemory = new WebAssembly.Memory({ initial: 1 });
    const newMemory = new WebAssembly.Memory({ initial: 1 });
    const oldGeneration = { memory: oldMemory };
    const newGeneration = { memory: newMemory };
    const processes = new Map([[7, oldGeneration]]);

    expect(isCurrentProcessGeneration(
      processes,
      7,
      oldGeneration,
      oldMemory,
    )).toBe(true);
    processes.set(7, newGeneration);
    expect(isCurrentProcessGeneration(
      processes,
      7,
      oldGeneration,
      oldMemory,
    )).toBe(false);
    expect(isCurrentProcessGeneration(
      processes,
      7,
      newGeneration,
      oldMemory,
    )).toBe(false);
    expect(isCurrentProcessGeneration(
      processes,
      7,
      newGeneration,
      newMemory,
      true,
    )).toBe(false);
  });

  it("drops discarded-image async and thread-channel state", async () => {
    vi.useFakeTimers();
    try {
      const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
      const otherMemory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
      const mainChannel = createChannel(7, memory, 0);
      const threadChannel = createChannel(7, memory, 256);
      const otherChannel = createChannel(8, otherMemory, 0);
      const worker = createWorker({
        processes: new Map([
          [7, { channels: [mainChannel, threadChannel], memory, source: memory }],
          [8, { channels: [otherChannel], memory: otherMemory, source: otherMemory }],
        ]),
        activeChannels: [mainChannel, threadChannel, otherChannel],
        pendingCancels: new Set([threadChannel, otherChannel]),
        stoppedPids: new Set([7, 8]),
        parkedChannelCompletions: new Map([
          [mainChannel, { prepared: {}, relistenRequested: true }],
          [otherChannel, { prepared: {}, relistenRequested: true }],
        ]),
        deferredStoppedChannels: new Map([
          [threadChannel, true],
          [otherChannel, true],
        ]),
        channelTids: new Map([
          ["7:256", 11],
          ["8:0", 8],
        ]),
        threadForkContexts: new Map([
          ["7:256", { fnPtr: 1, argPtr: 2 }],
          ["8:0", { fnPtr: 3, argPtr: 4 }],
        ]),
      });
      const parkedMain = worker.parkedChannelCompletions.get(mainChannel);
      worker.parkedChannelCompletions.delete(mainChannel);
      worker.stoppedPids.delete(7);
      const pendingAttachment = await issueThreadAttachment(
        worker,
        mainChannel,
        11,
      );
      if (parkedMain) {
        worker.parkedChannelCompletions.set(mainChannel, parkedMain);
      }
      worker.stoppedPids.add(7);

      worker.prepareProcessForExec(7);

      expect(worker.processes.has(7)).toBe(true);
      expect(worker.processes.get(7).channels).toEqual([]);
      expect(worker.isExecHandoffActive(7)).toBe(true);
      expectGateFailureCause(
        () => worker.attachThreadChannel(pendingAttachment, 512),
        "replacing its image",
      );
      expect(worker.processes.has(8)).toBe(true);
      expect(worker.activeChannels).toEqual([otherChannel]);
      expect(worker.pendingCancels.has(threadChannel)).toBe(false);
      expect(worker.pendingCancels.has(otherChannel)).toBe(true);
      expect(worker.stoppedPids.has(7)).toBe(true);
      expect(worker.stoppedPids.has(8)).toBe(true);
      expect(worker.parkedChannelCompletions.has(mainChannel)).toBe(false);
      expect(worker.parkedChannelCompletions.has(otherChannel)).toBe(true);
      expect(worker.deferredStoppedChannels.has(threadChannel)).toBe(false);
      expect(worker.deferredStoppedChannels.has(otherChannel)).toBe(true);
      expect(worker.channelTids.has("7:256")).toBe(false);
      expect(worker.channelTids.get("8:0")).toBe(8);
      expect(worker.threadForkContexts.has("7:256")).toBe(false);
      expect(worker.threadForkContexts.has("8:0")).toBe(true);
    } finally {
      vi.restoreAllMocks();
      vi.useRealTimers();
    }
  });

  it("rejects an old-memory clone after replacement registration", async () => {
    const oldMemory = new WebAssembly.Memory({ initial: 1 });
    const newMemory = new WebAssembly.Memory({ initial: 1 });
    const oldChannel = createChannel(7, oldMemory, 0);
    const worker = createWorker({
      processes: new Map([[7, { channels: [oldChannel], memory: oldMemory, source: oldMemory }]]),
      activeChannels: [oldChannel],
    });
    const pendingAttachment = await issueThreadAttachment(
      worker,
      oldChannel,
      11,
      1,
      2,
    );
    worker.processes.set(7, { channels: [], memory: newMemory, source: newMemory });

    expect(() => worker.attachThreadChannel(pendingAttachment, 512)).toThrow("changed memory generation");
    expect(worker.isProcessExecutionActive(7)).toBe(true);
    expect(worker.processes.get(7).channels).toEqual([]);
  });

  it("drops a stale retry before consulting replacement process state", () => {
    const oldMemory = new WebAssembly.Memory({ initial: 1 });
    const newMemory = new WebAssembly.Memory({ initial: 1 });
    const oldChannel = createChannel(7, oldMemory, 0);
    const newChannel = createChannel(7, newMemory, 0);
    const getProcessExitSignal = vi.fn(() => 11);
    const handleProcessTerminated = vi.fn();
    const handleSyscall = vi.fn();
    const worker = createWorker({
      processes: new Map([[7, { channels: [newChannel], memory: newMemory, source: newMemory }]]),
      getProcessExitSignal,
      handleProcessTerminated,
      handleSyscall,
    });

    worker.retrySyscall(oldChannel);

    expect(getProcessExitSignal).not.toHaveBeenCalled();
    expect(handleProcessTerminated).not.toHaveBeenCalled();
    expect(handleSyscall).not.toHaveBeenCalled();
  });

  it("rejects an exec call on a busy gate without queuing it for later", async () => {
    const calls: Record<string, ReturnType<typeof vi.fn>> = {
      kernel_exec_request_read: vi.fn(() => -22),
      kernel_exec_target_cancel: vi.fn(() => 0),
      kernel_exec_target_size: vi.fn(() => 8n),
      kernel_exec_target_read: vi.fn(() => 0),
    };
    let contended: unknown[] = [];
    let worker: any;
    worker = createWorker({
      kernelInstance: {
        exports: {
          ...calls,
          // Any export holding the gate: the calls below arrive meanwhile.
          kernel_drain_wakeup_events: () => {
            if (contended.length > 0) return 0;
            contended = [
              () => worker.execRequestArguments(100, 5),
              () => worker.execRequestRefusal(100, 5),
              () => worker.execTargetCancel(100, 41),
              () => worker.execTargetSize(100, 41),
              () => worker.execTargetRead(100, 41, 0n, new Uint8Array(8)),
            ].map((call) => {
              try {
                return call();
              } catch (error) {
                return error;
              }
            });
            return 0;
          },
        },
      },
    });

    worker.testAuthority.drainWakeupEventsForTest();
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(contended).toEqual(Array(5).fill(expect.any(KernelReentrantEntryError)));
    for (const call of Object.values(calls)) expect(call).not.toHaveBeenCalled();
  });

  it("reads a target at an offset beyond 4 GiB", () => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 8 });
    const read = vi.fn((_pid: number, _target: number, _offset: bigint, out: number, capacity: number) => {
      new Uint8Array(kernelMemory.buffer, out, capacity).set([4, 5, 6]);
      return 3;
    });
    const worker = createWorker({ kernelMemory, kernelInstance: { exports: { kernel_exec_target_read: read } } });
    const destination = new Uint8Array(3);
    expect(worker.execTargetRead(7, 31, 0x1_0000_0001n, destination)).toBe(3);
    expect(read.mock.calls[0].slice(0, 3)).toEqual([7, 31, 0x1_0000_0001n]);
    expect(destination).toEqual(Uint8Array.of(4, 5, 6));
  });

  it("drops a stale channel listener after the pid is re-registered", async () => {
    const oldMemory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const newMemory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const oldChannel = createChannel(7, oldMemory, 0);
    const newChannel = createChannel(7, newMemory, 0);
    const kernelHandleChannel = vi.fn(() => 0);
    const worker = createWorker({
      processes: new Map([[7, { channels: [oldChannel], memory: oldMemory, source: oldMemory }]]),
      activeChannels: [oldChannel],
      usePolling: false,
      relistenBatchSize: 64,
      kernelInstance: {
        exports: { kernel_handle_channel: kernelHandleChannel },
      },
    });

    let wake!: (value: "ok") => void;
    const waited = new Promise<"ok">((resolve) => { wake = resolve; });
    const waitAsync = vi.spyOn(Atomics, "waitAsync").mockReturnValue({
      async: true,
      value: waited,
    } as any);
    try {
      worker.listenOnChannel(oldChannel);
      worker.processes.set(7, { channels: [newChannel], memory: newMemory, source: newMemory });
      worker.activeChannels = [newChannel];
      wake("ok");
      await waited;
      await Promise.resolve();

      expect(waitAsync).toHaveBeenCalledTimes(1);
      expect(kernelHandleChannel).not.toHaveBeenCalled();

      // Even if the discarded mailbox becomes pending later, entering the
      // listener directly cannot dispatch it into the replacement process.
      Atomics.store(oldChannel.i32View, 0, 1);
      worker.listenOnChannel(oldChannel);
      expect(kernelHandleChannel).not.toHaveBeenCalled();
    } finally {
      waitAsync.mockRestore();
    }
  });

  it("keeps replacement retry state when an old-generation timer fires", () => {
    vi.useFakeTimers();
    try {
      const oldMemory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
      const newMemory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
      const oldChannel = createChannel(7, oldMemory, 0);
      const newChannel = createChannel(7, newMemory, 0);
      const kernelHandleChannel = vi.fn(() => 0);
      const worker = createWorker({
        processes: new Map([[7, { channels: [oldChannel], memory: oldMemory, source: oldMemory }]]),
        kernelInstance: {
          exports: { kernel_handle_channel: kernelHandleChannel },
        },
        profileData: null,
      });

      worker.handleBlockingRetry(oldChannel, 999, [0, 0, 0, 0, 0, 0]);
      vi.advanceTimersByTime(5);

      worker.processes.set(7, { channels: [newChannel], memory: newMemory, source: newMemory });
      worker.handleBlockingRetry(newChannel, 999, [0, 0, 0, 0, 0, 0]);
      expect(worker.pendingPollRetries.has(oldChannel)).toBe(true);
      expect(worker.pendingPollRetries.has(newChannel)).toBe(true);

      vi.advanceTimersByTime(5);
      expect(worker.pendingPollRetries.has(oldChannel)).toBe(false);
      expect(worker.pendingPollRetries.has(newChannel)).toBe(true);
      expect(kernelHandleChannel).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("accepts bounded metadata above 64 KiB and rejects truthful overflows", () => {
    const worker = createWorker({});
    const aboveHistoricalLimit = Array.from({ length: 20 }, () => "x".repeat(4096));

    expect(worker.validateExecMetadata(["program"], aboveHistoricalLimit)).toBe(0);
    expect(
      worker.validateExecMetadata(
        Array(PROCESS_STARTUP_MAX_ARGV_COUNT).fill(""),
        Array(PROCESS_STARTUP_MAX_ENVP_COUNT).fill(""),
      ),
    ).toBe(0);
    expect(
      worker.validateExecMetadata(
        Array(PROCESS_STARTUP_MAX_ARGV_COUNT + 1).fill(""),
        [],
      ),
    ).toBe(-7);
    expect(
      worker.validateExecMetadata(
        [],
        Array(PROCESS_STARTUP_MAX_ENVP_COUNT + 1).fill(""),
      ),
    ).toBe(-7);
    expect(worker.validateExecMetadata(["x".repeat(65_537)], [])).toBe(-7);
    expect(worker.validateExecMetadata([], Array.from({ length: 1024 }, () => "x".repeat(4096))))
      .toBe(-7);
  });

  it("accounts ARG_MAX using the exec caller's pointer width", () => {
    const worker = createWorker({});
    const nearBoundary = Array(PROCESS_STARTUP_MAX_ARGV_COUNT)
      .fill("x".repeat(1016));

    expect(worker.validateExecMetadata(nearBoundary, [], 4)).toBe(0);
    expect(worker.validateExecMetadata(nearBoundary, [], 8)).toBe(-7);
  });

  it("hands an exec to the kernel, and gives the caller the errno of one it refuses", () => {
    for (const [syscall, args, expected] of [
      [HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE, [0x800, 0x1000, 0x2000], [-100, 0x800n, 0x1000n, 0x2000n, 0]],
      [HOST_INTERCEPTED_SYSCALLS.SYS_EXECVEAT, [5, 0x800, 0x1000, 0x2000, 0x1000], [5, 0x800n, 0x1000n, 0x2000n, 0x1000]],
    ] as const) {
      const memory = new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });
      const channel = createChannel(7, memory, 0);
      const launch = vi.fn(() => -7n), onLaunch = vi.fn();
      const worker = createWorker({
        processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
        callbacks: { onLaunch },
        kernelInstance: { exports: { kernel_launch_exec: launch } },
      });
      writeChannelSyscall(channel, syscall, [...args]);
      worker.handleSyscall(channel);
      expect(launch).toHaveBeenCalledExactlyOnceWith(7, 7, ...expected);
      expect(onLaunch).not.toHaveBeenCalled();
      expect(readChannelCompletion(channel)).toEqual({ status: CHANNEL_STATUS_COMPLETE, returnValue: -1, errno: 7 });
    }
  });

  it("flushes file-backed mappings before commit and forgets them afterward", () => {
    const memory = new WebAssembly.Memory({ initial: 1 });
    const channel = { pid: 7, memory, source: memory };
    const kernelMemory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
    const writes: Array<{ fd: number; length: number; offset: number }> = [];
    const kernelHandleChannel = vi.fn((scratch: number) => {
      const view = new DataView(kernelMemory.buffer, scratch);
      const length = Number(view.getBigInt64(
        CH_ARGS + 2 * CH_ARG_SIZE,
        true,
      ));
      writes.push({
        fd: Number(view.getBigInt64(CH_ARGS, true)),
        length,
        offset: Number(view.getBigInt64(CH_ARGS + 3 * CH_ARG_SIZE, true)),
      });
      view.setBigInt64(CH_RETURN, BigInt(length), true);
      return 0;
    });
    const worker = createWorker({
      processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
      sharedMappings: new Map([[7, new Map([
        [0x1000, { fd: 4, fileOffset: 0x2000, len: 0x3000, writable: true }],
      ])]]),
      kernelMemory,
      kernelInstance: {
        exports: { kernel_handle_channel: kernelHandleChannel },
      },
    });

    expect(worker.prepareAddressSpaceForExec(7)).toBe(0);

    expect(writes).toEqual([{
      fd: 4,
      length: 0x3000,
      offset: 0x2000,
    }]);
    expect(worker.sharedMappings.has(7)).toBe(true);
    expect(worker.finalizeAddressSpaceForExec(7)).toBe(0);
    expect(worker.sharedMappings.has(7)).toBe(false);
  });

  it("retains mapping trackers when a pre-commit flush fails", () => {
    const memory = new WebAssembly.Memory({ initial: 1 });
    const kernelMemory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
    const worker = createWorker({
      processes: new Map([[7, { channels: [{ pid: 7, memory }], memory, source: memory }]]),
      sharedMappings: new Map([[7, new Map([
        [0x1000, { fd: 4, fileOffset: 0, len: 0x1000, writable: true }],
      ])]]),
      kernelMemory,
      kernelInstance: {
        exports: {
          kernel_handle_channel: (scratch: number) => {
            new DataView(kernelMemory.buffer, scratch)
              .setBigInt64(CH_RETURN, 0n, true);
            return 0;
          },
        },
      },
    });

    expect(worker.prepareAddressSpaceForExec(7)).toBe(-5);
    expect(worker.sharedMappings.has(7)).toBe(true);
  });

  it("does not flush read-only shared mappings during exec", () => {
    const memory = new WebAssembly.Memory({ initial: 1 });
    const kernelHandleChannel = vi.fn(() => 0);
    const worker = createWorker({
      processes: new Map([[7, { channels: [{ pid: 7, memory }], memory, source: memory }]]),
      sharedMappings: new Map([[7, new Map([
        [0x1000, { fd: 4, fileOffset: 0, len: 0x1000, writable: false }],
      ])]]),
      kernelInstance: {
        exports: { kernel_handle_channel: kernelHandleChannel },
      },
    });

    expect(worker.prepareAddressSpaceForExec(7)).toBe(0);
    expect(kernelHandleChannel).not.toHaveBeenCalled();
  });

  it("tracks mmap writeback only for kernel-classified writable regular fds", () => {
    const worker = createWorker({
      kernelInstance: {
        exports: {
          kernel_fd_supports_mmap_writeback: (_pid: number, fd: number) =>
            fd === 4 ? 1 : 0,
        },
      },
    });

    expect(worker.fdSupportsMmapWriteback(7, 4)).toBe(true);
    expect(worker.fdSupportsMmapWriteback(7, 5)).toBe(false);
  });

  it("reacquires pwrite scratch views after kernel memory growth", () => {
    const processMemory = new WebAssembly.Memory({ initial: 2 });
    const kernelMemory = new WebAssembly.Memory({ initial: 2, maximum: 4 });
    const channel = createChannel(7, processMemory, 0);
    let calls = 0;
    const worker = createWorker({
      currentHandlePid: 0,
      processes: new Map([[7, { channels: [channel], memory: processMemory, source: processMemory }]]),
      sharedMappings: new Map([[7, new Map([
        [0x1000, {
          fd: 4,
          fileOffset: 0,
          len: CH_DATA_SIZE + 4,
          writable: true,
        }],
      ])]]),
      kernelMemory,
      kernelInstance: {
        exports: {
          kernel_handle_channel: (offset: number) => {
            const args = new DataView(kernelMemory.buffer, offset);
            const requested = Number(args.getBigInt64(
              CH_ARGS + 2 * CH_ARG_SIZE,
              true,
            ));
            kernelMemory.grow(1);
            new DataView(kernelMemory.buffer, offset).setBigInt64(
              CH_RETURN,
              BigInt(requested),
              true,
            );
            calls++;
          },
        },
      },
    });

    expect(worker.prepareAddressSpaceForExec(7)).toBe(0);
    expect(calls).toBe(2);
    expect(worker.currentHandlePid).toBe(0);
  });

  it("publishes SysV attachments before commit and forgets the mirrors after", () => {
    const memory = new WebAssembly.Memory({ initial: 1 });
    new Uint8Array(memory.buffer, 0x1000, 4).set([1, 2, 3, 4]);
    const kernelMemory = new WebAssembly.Memory({ initial: 2 });
    const sysv = createKernelSharedMappingStub();
    sysv.seed(7, 0x1000, { segId: 3, size: 4, readOnly: false });
    const worker = createWorker({
      processes: new Map([[7, { channels: [{ pid: 7, memory }], memory, source: memory }]]),
      kernelSharedMappingPids: new Set([7]),
      currentHandlePid: 0,
      kernelMemory,
      getKernelMem: () => new Uint8Array(kernelMemory.buffer),
      toKernelPtr: (value: number) => value,
      kernelInstance: {
        exports: sysv.exports,
      },
    });

    // The preflight must force a final publication while the old address
    // space is still readable, but must not touch attachment identity: a
    // failed exec has to be able to keep using it.
    expect(worker.prepareAddressSpaceForExec(7)).toBe(0);
    expect(sysv.callsTo("kernel_shared_mapping_sync_process")).toEqual([
      { name: "kernel_shared_mapping_sync_process", args: [7, 1] },
    ]);
    expect(sysv.count(7)).toBe(1);

    // The Rust exec commit already drained the attachment records, so
    // finalization forgets the mirror WITHOUT detaching: repeating the detach
    // would release a different same-segment attachment.
    expect(worker.finalizeAddressSpaceForExec(7)).toBe(0);
    expect(sysv.callsTo("kernel_shared_mapping_release_process")).toEqual([
      { name: "kernel_shared_mapping_release_process", args: [7, 0, 0] },
    ]);
    expect(sysv.count(7)).toBe(0);
  });

  // Epoll registrations need no exec-time pruning here: the kernel owns them
  // and drops those whose description close-on-exec closed.
  it("keeps a listener whose original descriptor an exec closed", () => {
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 8 });
    const listener = {
      server: { close: vi.fn() },
      pid: 7,
      port: 8080,
      connections: new Set(),
    };
    const worker = createWorker({
      processes: pendingExecProcesses(),
      currentHandlePid: 0,
      kernelMemory,
      kernelInstance: {
        exports: {
          kernel_program_report: replacement(kernelMemory),
          kernel_fd_is_open: (_pid: number, fd: number) => fd === 2048 ? 1 : 0,
          kernel_get_fd_accept_wake_idx: (_pid: number, fd: number) =>
            fd === 2048 ? 41 : -1,
          kernel_find_listener_fd_by_accept_wake: (_pid: number, wakeIdx: number) =>
            wakeIdx === 41 ? 2048 : -1,
        },
      },
      tcpListenerTargets: new Map([[8080, [{
        pid: 7,
        fd: 4,
        acceptWakeIdx: 41,
      }]]]),
      tcpListeners: new Map([["7:4", listener]]),
    });

    worker.programReport(encodeProgramRecords([PREPARED]), () => {});
    expect(worker.tcpListenerTargets.get(8080)).toEqual([{
      pid: 7,
      fd: 2048,
      acceptWakeIdx: 41,
    }]);
    expect(worker.tcpListeners.get("7:2048")).toEqual(listener);
    expect(listener.server.close).not.toHaveBeenCalled();
  });

  it("finalizes signal death during the exec handoff exactly once", () => {
    const getParentPid = vi.fn(() => 0);
    const onExit = vi.fn();
    const worker = createWorker({
      hostReaped: new Set(),
      callbacks: { onExit },
      kernelInstance: {
        exports: {
          kernel_get_parent_pid: getParentPid,
          kernel_get_process_exit_signal: () => 15,
        },
      },
      sharedMappings: new Map([[7, new Map([[0x1000, { fd: 4 }]])]]),
    });

    expect(worker.finalizeExecHandoffTermination(7)).toBe(15);
    expect(worker.finalizeExecHandoffTermination(7)).toBe(15);
    expect(getParentPid).toHaveBeenCalledOnce();
    expect(getParentPid).toHaveBeenCalledWith(7);
    expect(onExit).toHaveBeenCalledTimes(1);
    expect(onExit).toHaveBeenCalledWith(7, 143);
    expect(worker.sharedMappings.has(7)).toBe(false);
  });

  it("fails when the required process-exit-signal export is absent", () => {
    const worker = createWorker({
      kernelInstance: {
        exports: {
          kernel_get_process_exit_signal: undefined,
        },
      },
    });

    expectGateFailureCause(
      () => worker.finalizeExecHandoffTermination(7),
      "Kernel missing required kernel_get_process_exit_signal export",
    );
  });

  it('does not publish an already acknowledged exit after host registration retirement', () => {
    const onExit = vi.fn(), getParentPid = vi.fn();
    const worker = createWorker({ callbacks: { onExit }, kernelInstance: { exports: {
      kernel_get_process_exit_signal: () => 9,
      kernel_get_process_exit_published: () => 1,
      kernel_get_parent_pid: getParentPid,
    } } });
    expect(worker.finalizeExecHandoffTermination(7)).toBe(9);
    expect(worker.finalizeExecHandoffTermination(7)).toBe(9);
    expect(onExit).not.toHaveBeenCalled(); expect(getParentPid).not.toHaveBeenCalled();
    expect(worker.hostReaped.size).toBe(0);
  });

  it("does not launch a signal-dead pending child or roll back its zombie", () => {
    const getParentPid = vi.fn(() => 0);
    const onExit = vi.fn();
    const removeProcess = vi.fn();
    const listenerClose = new Map([
      [8, vi.fn()],
      [9, vi.fn()],
      [10, vi.fn()],
      [11, vi.fn()],
    ]);
    const worker = createWorker({
      hostReaped: new Set(),
      callbacks: { onExit },
      kernelInstance: {
        exports: {
          kernel_get_parent_pid: getParentPid,
          kernel_get_process_exit_signal: (pid: number) => {
            if (pid === 8) return 9;
            if (pid === 9) return -1;
            if (pid === 10) return 0;
            return -3;
          },
          kernel_remove_process: removeProcess,
        },
      },
      tcpListeners: new Map(
        Array.from(listenerClose, ([pid, close]) => [
          `${pid}:4`,
          {
            server: { close },
            pid,
            port: 8000 + pid,
            connections: new Set(),
          },
        ]),
      ),
    });

    expect(worker.shouldLaunchPendingChild(8)).toBe(false);
    expect(worker.shouldLaunchPendingChild(9)).toBe(true);
    expect(worker.shouldLaunchPendingChild(10)).toBe(false);
    expect(worker.shouldLaunchPendingChild(11)).toBe(false);
    expect(getParentPid).toHaveBeenCalledWith(8);
    expect(onExit).toHaveBeenCalledWith(8, 137);
    expect(listenerClose.get(8)).toHaveBeenCalledOnce();
    expect(listenerClose.get(9)).not.toHaveBeenCalled();
    expect(listenerClose.get(10)).toHaveBeenCalledOnce();
    expect(listenerClose.get(11)).toHaveBeenCalledOnce();
    expect(removeProcess).not.toHaveBeenCalled();
  });
});

const workerKernelExports = new WeakMap<
  CentralizedKernelWorker,
  Record<string, unknown>
>();
const workerKernelMemories = new WeakMap<
  CentralizedKernelWorker,
  WebAssembly.Memory
>();
const workerScratchPointers = new WeakMap<CentralizedKernelWorker, number>();

function pendingExecProcesses(pid = 7): Map<number, unknown> {
  const memory = new WebAssembly.Memory({
    initial: 2,
    maximum: 2,
    shared: true,
  });
  const channelOffset = 0;
  const view = new DataView(memory.buffer, channelOffset);
  view.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
  view.setUint32(CH_SYSCALL, HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE, true);
  const channel = {
    source: memory,
    pid,
    memory,
    channelOffset,
    i32View: new Int32Array(memory.buffer, channelOffset),
    consecutiveSyscalls: 0,
  };
  return new Map([[pid, { pid, execGeneration: 0n, memory, source: memory, channels: [channel] }]]);
}

function createWorker(overrides: Record<string, unknown>): any {
  const callbacks = (overrides.callbacks ?? {}) as ConstructorParameters<
    typeof CentralizedKernelWorker
  >[2];
  const io = (overrides.io ?? { network: undefined }) as ConstructorParameters<
    typeof CentralizedKernelWorker
  >[1];
  const worker = createCentralizedKernelWorkerTestDouble({ callbacks, io });

  // Seed only real writable state slots. Method shadows and raw
  // instance/memory fields are deliberately ignored: the test must exercise
  // the frozen production methods against one genuine gated Wasm instance.
  for (const [name, value] of Object.entries(overrides)) {
    if (name === "callbacks" || name === "io") continue;
    if (Object.prototype.hasOwnProperty.call(worker, name)) {
      Reflect.set(worker, name, value);
    }
  }

  const suppliedInstance = overrides.kernelInstance as
    | { exports?: Record<string, unknown> }
    | undefined;
  const suppliedExports = suppliedInstance?.exports ?? {};
  const exports: Record<string, unknown> = { ...suppliedExports };
  if (!Object.prototype.hasOwnProperty.call(suppliedExports, 'kernel_get_process_exit_published')) {
    exports.kernel_get_process_exit_published = () => 0;
  }
  if (!Object.prototype.hasOwnProperty.call(
    suppliedExports,
    "kernel_get_process_exit_signal",
  )) {
    exports.kernel_get_process_exit_signal = vi.fn(() => -1);
  }
  if (!Object.prototype.hasOwnProperty.call(
    suppliedExports,
    "kernel_handle_channel",
  )) {
    exports.kernel_handle_channel = vi.fn(() => 0);
  }
  if (!Object.prototype.hasOwnProperty.call(
    suppliedExports,
    "kernel_process_secure_exec",
  )) {
    exports.kernel_process_secure_exec = vi.fn(() => 0);
  }
  for (const name of [
    "kernel_drain_wakeup_events",
    "kernel_get_parent_pid",
    "kernel_get_process_state",
    "kernel_set_current_tid",
    "kernel_trace_syscall",
    "kernel_thread_exit",
    "kernel_validate_task",
  ]) {
    if (!Object.prototype.hasOwnProperty.call(suppliedExports, name)) {
      exports[name] = vi.fn(() => 0);
    }
  }
  // Fixtures that commit an exec model Rust having moved the process past
  // every image registered here, so it retires their channels' requests.
  if (!Object.prototype.hasOwnProperty.call(suppliedExports, "kernel_image_request")) {
    exports.kernel_image_request = vi.fn(() => IMAGE_REQUEST_EXEC_RETIRED);
  }
  const kernelMemory = overrides.kernelMemory instanceof WebAssembly.Memory
    ? overrides.kernelMemory
    : new WebAssembly.Memory({ initial: 4, maximum: 8 });
  if (!("kernel_set_main_channel_addr" in exports)) {
    exports.kernel_set_main_channel_addr = vi.fn(() => 0);
  }
  const requestedPointerWidth = (
    overrides.kernel as { getKernelPtrWidth?: () => unknown } | undefined
  )?.getKernelPtrWidth?.();
  const pointerWidth = requestedPointerWidth === 8 ? 8 : 4;
  const scratchPointer = typeof overrides.scratchPointer === "number"
    ? overrides.scratchPointer
    : 128;
  installKernelWorkerTestScratch(
    worker,
    kernelMemory,
    scratchPointer,
    pointerWidth,
    {
      kernelExports: exports,
      kernelExportNames: [
        "kernel_take_process_timer_cleanup",
        "kernel_thread_create",
        "kernel_thread_launch_failed",
        // registerProcess reads the mandatory image generation under its
        // kernel entry. Listing the export without an implementation binds
        // the scratch fixture's neutral fresh-process generation; a test
        // that models exec supplies its own through kernelInstance.exports.
        "kernel_get_process_exec_generation",
        ...Object.entries(exports)
          .filter(([, value]) => typeof value === "function")
          .map(([name]) => name),
      ],
    },
  );
  workerKernelExports.set(worker, exports);
  workerKernelMemories.set(worker, kernelMemory);
  workerScratchPointers.set(worker, scratchPointer);
  return worker;
}

function workerScratchPointer(worker: CentralizedKernelWorker): number {
  const pointer = workerScratchPointers.get(worker);
  if (pointer === undefined) throw new Error("test worker has no scratch pointer");
  return pointer;
}

function expectGateFailureCause(
  operation: () => void,
  expectedMessage: string,
): void {
  let failure: unknown;
  try {
    operation();
  } catch (error) {
    failure = error;
  }
  expect(failure).toBeInstanceOf(Error);
  const cause = (failure as Error & { cause?: unknown }).cause;
  expect(cause).toBeInstanceOf(Error);
  expect((cause as Error).message).toContain(expectedMessage);
}

async function issueThreadAttachment(
  worker: CentralizedKernelWorker,
  channel: ReturnType<typeof createChannel>,
  tid: number,
  fnPtr = 1,
  argPtr = 2,
) {
  let attachment: Parameters<CentralizedKernelWorker["attachThreadChannel"]>[0]
    | undefined;
  new DataView(channel.memory.buffer, channel.channelOffset)
    .setUint32(CH_DATA, fnPtr, true);
  new DataView(channel.memory.buffer, channel.channelOffset)
    .setUint32(CH_DATA + 4, argPtr, true);
  (worker as any).callbacks = {
    onClone: (
      value: Parameters<CentralizedKernelWorker["attachThreadChannel"]>[0],
    ) => {
      attachment = value;
      return new Promise<void>(() => {});
    },
  };
  const exports = workerKernelExports.get(worker);
  if (!exports) throw new Error("test worker has no gated export resolver");
  const kernelMemory = workerKernelMemories.get(worker);
  if (!kernelMemory) throw new Error("test worker has no kernel Memory");
  Object.assign(exports, threadExports(kernelMemory, (pid) => registeredMemory(worker, pid), () => tid));
  const processView = new DataView(
    channel.memory.buffer,
    channel.channelOffset,
  );
  processView.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
  processView.setUint32(CH_SYSCALL, ABI_SYSCALLS.Clone, true);
  for (let index = 0; index < 6; index++) {
    processView.setBigInt64(CH_ARGS + index * CH_ARG_SIZE, 0n, true);
  }
  (worker as any).handleSyscall(channel);
  for (let index = 0; index < 8 && !attachment; index++) {
    await Promise.resolve();
  }
  if (!attachment) throw new Error("clone callback did not receive attachment");
  return attachment;
}

function writeChannelSyscall(
  channel: ReturnType<typeof createChannel>,
  syscall: number,
  args: readonly number[],
): void {
  const view = new DataView(
    channel.memory.buffer,
    channel.channelOffset,
  );
  view.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
  view.setUint32(CH_SYSCALL, syscall, true);
  for (let index = 0; index < 6; index++) {
    view.setBigInt64(
      CH_ARGS + index * CH_ARG_SIZE,
      BigInt(args[index] ?? 0),
      true,
    );
  }
}

function readChannelStatus(
  channel: ReturnType<typeof createChannel>,
): number {
  return new DataView(
    channel.memory.buffer,
    channel.channelOffset,
  ).getUint32(CH_STATUS, true);
}

function readChannelCompletion(
  channel: ReturnType<typeof createChannel>,
): { status: number; returnValue: number; errno: number } {
  const view = new DataView(
    channel.memory.buffer,
    channel.channelOffset,
  );
  return {
    status: view.getUint32(CH_STATUS, true),
    returnValue: Number(view.getBigInt64(CH_RETURN, true)),
    errno: view.getUint32(CH_ERRNO, true),
  };
}

async function flushMicrotasks(turns = 16): Promise<void> {
  for (let index = 0; index < turns; index++) {
    await Promise.resolve();
  }
}

async function flushMicrotasksUntil(
  condition: () => boolean,
  failureMessage: string,
  turns = 32,
): Promise<void> {
  for (let index = 0; index < turns; index++) {
    if (condition()) return;
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
  }
  if (!condition()) throw new Error(failureMessage);
}

function createChannel(pid: number, memory: WebAssembly.Memory, channelOffset: number): any {
  return {
    source: memory,
    pid,
    memory,
    channelOffset,
    i32View: new Int32Array(memory.buffer, channelOffset),
    consecutiveSyscalls: 0,
  };
}
