import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { computeProcessMemoryLayout } from "../src/process-memory";
import { memoryGroupSourceDigest, sharedMemoryProgramPath } from "../src/shared-memory-program";
import { groupMemoryLayout } from './support/group-memory-layout';
import { captureProcessRead, processDataView } from "../src/process-memory-views";
import { readFileSync } from "node:fs";
import { afterAll, describe, expect, it, vi } from "vitest";
import {
  decodeExecTargetAdmission,
  launchPreparedExecTarget,
  prepareSdkGroupImage,
  readPreparedExecTarget,
  type ExecTargetAdmission,
  type PreparedExecKernel,
  type PreparedExecBackend,
  type PreparedExecLaunchOptions,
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
} from "../src/generated/abi";
import { EXEC_RETIRE_SIGNAL_CODE } from "../src/worker-protocol";
import { GROUPED_WORKER_EXTENSIONS } from "../src/program-extensions";
import { KernelReentrantEntryError } from "../src/kernel-entry-gate";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";

import { createKernelSharedMappingStub } from "./support/kernel-shared-mapping-stub";
const preparedExecProduct = compileSdkFixture(new URL("../../programs/exec-child.c", import.meta.url), [], { forkInstrument: true });
const preparedExecFixture = new Uint8Array(readFileSync(preparedExecProduct.programPath));
afterAll(() => preparedExecProduct.cleanup());

function preparedExecExports(memory: WebAssembly.Memory) {
  return {
    kernel_exec_target_prepare: vi.fn(() => 31),
    kernel_exec_target_size: vi.fn(() => BigInt(preparedExecFixture.byteLength)),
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
      const count = Math.min(
        capacity,
        preparedExecFixture.byteLength - offset,
      );
      new Uint8Array(memory.buffer, destination, count).set(
        preparedExecFixture.subarray(offset, offset + count),
      );
      return count;
    }),
    kernel_exec_target_cancel: vi.fn(() => 0),
    kernel_exec_target_admit: admitProgram(memory),
  };
}

/** A kernel double that decides every target is a runnable program. */
function admitProgram(memory: WebAssembly.Memory) {
  return vi.fn((_pid: number, _target: number, _abi: number, out: number) => {
    new Uint8Array(memory.buffer)[out] = 0;
    return 1;
  });
}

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
function shareProgramImage(bytes: ArrayBuffer): SharedArrayBuffer {
  const image = new SharedArrayBuffer(bytes.byteLength);
  new Uint8Array(image).set(new Uint8Array(bytes));
  return image;
}

describe("exec metadata through explicit image sources", () => {
  it.each([4, 8] as const)("reads scattered strings and unaligned wasm%s pointer arrays", pointerWidth => {
    const { fixture, source } = groupedExecInput(), worker = createWorker({});
    const array = 65536 - 2, string = 2 * 65536 - 3, text = "héllo🙂";
    try {
      source.writeBytes(string, new TextEncoder().encode(text + "\0"));
      const view = processDataView(source);
      if (pointerWidth === 8) {
        view.setBigUint64(array, BigInt(string), true); view.setBigUint64(array + 8, 0n, true);
      } else {
        view.setUint32(array, string, true); view.setUint32(array + 4, 0, true);
      }
      expect(worker.readMetadataVectorFromProcess(captureProcessRead(source), array, pointerWidth)).toEqual({ values: [new TextEncoder().encode(text)] });
    } finally { fixture.close(); }
  });

  it("stops at a NUL before a hole and reports EFAULT when the string reaches it", () => {
    const { fixture, source, ptes } = groupedExecInput(), worker = createWorker({});
    const path = 65536 - 2;
    try {
      source.writeBytes(path, Uint8Array.of(47, 120, 0));
      const saved = ptes[1]; ptes[1] &= ~1;
      expect(worker.readExecPathFromProcess(captureProcessRead(source), path)).toEqual({ errno: 14 });
      source.writeBytes(path, Uint8Array.of(47, 0));
      expect(worker.readExecPathFromProcess(captureProcessRead(source), path)).toEqual({ value: "/" });
      ptes[1] = saved;
    } finally { fixture.close(); }
  });

  it("does not require unrelated image pages while decoding argv", () => {
    const { fixture, source, ptes } = groupedExecInput(), worker = createWorker({});
    const array = 2 * 65536 - 2, string = 3 * 65536 - 2;
    try {
      source.writeBytes(string, new TextEncoder().encode("arg\0"));
      processDataView(source).setUint32(array, string, true);
      processDataView(source).setUint32(array + 4, 0, true);
      ptes[0] &= ~1;
      expect(worker.readMetadataVectorFromProcess(captureProcessRead(source), array, 4)).toEqual({ values: [new TextEncoder().encode("arg")] });
    } finally { fixture.close(); }
  });

  it("refuses metadata outside the captured native extent after growth", () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
    const captured = captureProcessRead(memory), worker = createWorker({});
    memory.grow(1);
    new Uint8Array(memory.buffer).set(new TextEncoder().encode("/x\0"), 65536 + 16);
    expect(worker.readExecPathFromProcess(captured, 65536 + 16)).toEqual({ errno: 14 });
    expect(worker.readExecPathFromProcess(captureProcessRead(memory), 65536 + 16)).toEqual({ value: "/x" });
  });

  it.each([HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE, HOST_INTERCEPTED_SYSCALLS.SYS_EXECVEAT])("refuses an unowned virtual exec transport before launching syscall %i", syscall => {
    const { fixture, source, ptes, memory } = groupedExecInput();
    const channel = { ...createChannel(7, memory, 6 * 65536), source }, onExec = vi.fn();
    const worker = createWorker({ processes: new Map([[7, { channels: [channel], memory, source }]]), callbacks: { onExec } });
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
      expect(onExec).not.toHaveBeenCalled();
      expect(view.getUint32(CH_STATUS, true)).toBe(CHANNEL_STATUS_PENDING);
    } finally { fixture.close(); }
  });
});

describe("exact virtual exec caller identity", () => {
  // These are unit checks of the prepared-target and native binding guards.
  // Synthetic virtual sources cannot dispatch: real SDK tests cover kernel
  // admission and completion publication through the actual ProcessTable.
  function prepareVirtualTarget(worker: any, registration: any, channel: any,
    path: string, argv: string[]) {
    const request = Object.freeze({ syscallNr: HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE });
    worker.activeChannelRequests.set(channel, request);
    const caller = { registration, channel, source: channel.source, request, tid: channel.pid };
    return launchPreparedExecTarget({
      kernel: worker,
      shareProgramImage,
      compileModule: bytes => WebAssembly.compile(bytes),
      ownerPid: channel.pid, pid: channel.pid, callerTid: channel.pid,
      diagnosticPath: path, argv, envp: [], expectedAbi: ABI_VERSION,
      prepareInitialTarget: () => worker.execTargetPrepare(channel.pid, channel.pid, -100, path, 0),
      prepareInterpreterTarget: interpreter => worker.execTargetPrepare(channel.pid, channel.pid, -100, interpreter, 0),
      commitTarget: (target, size, consumed) => worker.kernelExecCommit(
        channel.pid, channel.pid, target, size, consumed, channel.memory, caller),
    }, worker.callbacks.onExec);
  }
  it.each(["image", "request"] as const)("cancels an old preparation without completing its replacement %s", async replacement => {
    const { fixture, source, memory } = groupedExecInput();
    const channel = { ...createChannel(7, memory, 6 * 65536), source };
    const registration = { pid: 7, channels: [channel], memory, source, ptrWidth: 4 };
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 8 });
    const exports = preparedExecExports(kernelMemory), commit = vi.fn(() => 0);
    let finish!: (value: any) => void;
    const decision = new Promise<any>(resolve => { finish = resolve; });
    const onExec = vi.fn(() => decision), discard = vi.fn(), start = vi.fn(async () => 0);
    const worker = createWorker({ processes: new Map([[7, registration]]), activeChannels: [channel],
      callbacks: { onExec }, kernelMemory, kernelAbiVersion: ABI_VERSION,
      kernelInstance: { exports: { ...exports, kernel_exec_commit: commit, kernel_get_process_exit_signal: () => -1 } } });
    try {
      const path = 65536 - 3, view = processDataView(source, channel.channelOffset);
      source.writeBytes(path, new TextEncoder().encode("/bin/next\0"));
      view.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
      view.setUint32(CH_SYSCALL, HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE, true);
      view.setBigInt64(CH_ARGS, BigInt(path), true);
      const pending = prepareVirtualTarget(worker, registration, channel, "/bin/next", []);
      await flushMicrotasksUntil(() => onExec.mock.calls.length === 1, "exec preflight did not start");
      let replacementView = view;
      if (replacement === "image") {
        const task = { group: 7, pid: 7, tid: 7, serial: 2n, generation: 1n };
        const { source: nextSource } = groupMemoryLayout({ receipt: task, initialPages: 8, memory: fixture.memory, rootPage: 2, replicaPage: 5, payloadPage: 16 });
        const next = { ...channel, source: nextSource };
        worker.processes.set(7, { ...registration, source: nextSource, channels: [next] });
        worker.activeChannels = [next]; replacementView = processDataView(nextSource, next.channelOffset);
        replacementView.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true);
        replacementView.setUint32(CH_SYSCALL, HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE, true);
      } else {
        worker.activeChannelRequests.set(channel, Object.freeze({ ...worker.activeChannelRequests.get(channel) }));
      }
      finish({ onCommitFailure: discard, startAfterCommit: start });
      expect(await pending).toBe(-3);
      expect(discard).toHaveBeenCalledOnce();
      // No I/O or compilation remains after this observed commit refusal.
      // Its remaining Promise reactions drain before the next host task.
      await new Promise<void>(resolve => setImmediate(resolve));
      expect(commit).not.toHaveBeenCalled(); expect(start).not.toHaveBeenCalled();
      expect(exports.kernel_exec_target_cancel).toHaveBeenCalledExactlyOnceWith(7, 31);
      expect(replacementView.getUint32(CH_STATUS, true)).toBe(CHANNEL_STATUS_PENDING);
      expect(replacementView.getBigInt64(CH_RETURN, true)).toBe(0n);
    } finally { fixture.close(); }
  });

  it("decodes scattered input and retains the prepared-target refusal", async () => {
    const { fixture, source, memory } = groupedExecInput();
    const channel = { ...createChannel(7, memory, 6 * 65536), source };
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 8 });
    const onExec = vi.fn(async () => -2);
    const registration = { pid: 7, channels: [channel], memory, source };
    const worker = createWorker({ processes: new Map([[7, registration]]),
      callbacks: { onExec }, kernelMemory, kernelAbiVersion: ABI_VERSION,
      kernelInstance: { exports: { ...preparedExecExports(kernelMemory), kernel_get_process_exit_signal: () => -1 } } });
    try {
      const path = 65536 - 3, array = 2 * 65536 - 2, argument = 3 * 65536 - 2;
      source.writeBytes(path, new TextEncoder().encode("/bin/next\0"));
      source.writeBytes(argument, Uint8Array.of(0xdf, 0, 0x62));
      const view = processDataView(source, channel.channelOffset);
      processDataView(source).setUint32(array, argument, true); processDataView(source).setUint32(array + 4, 0, true);
      view.setUint32(CH_STATUS, CHANNEL_STATUS_PENDING, true); view.setUint32(CH_SYSCALL, HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE, true);
      view.setBigInt64(CH_ARGS, BigInt(path), true); view.setBigInt64(CH_ARGS + CH_ARG_SIZE, BigInt(array), true);
      const captured = captureProcessRead(source);
      const decodedPath = worker.readExecPathFromProcess(captured, path);
      const decodedArgv = worker.readMetadataVectorFromProcess(captured, array, 4);
      expect(decodedPath).toEqual({ value: "/bin/next" });
      expect(decodedArgv).toEqual({ values: [Uint8Array.of(0xdf)] });
      expect(await prepareVirtualTarget(worker, registration, channel,
        decodedPath.value, decodedArgv.values)).toBe(-2);
      expect(onExec).toHaveBeenCalledOnce(); expect(onExec.mock.calls[0][0].argv).toEqual([Uint8Array.of(0xdf)]);
      // A prepared-target refusal is not permission to publish an unowned
      // synthetic channel. The real SDK path checks errno publication.
      expect(view.getUint32(CH_STATUS, true)).toBe(CHANNEL_STATUS_PENDING);
      expect(view.getBigInt64(CH_RETURN, true)).toBe(0n);
    } finally { fixture.close(); }
  });
});

describe("opaque prepared exec target launch", () => {
  it.each(["prepare", "interpreter", "size", "read", "admit", "cancel", "commit"])(
    "retries %s contention without lending or repeating consumed authority",
    async phase => {
      const script = new TextEncoder().encode("#!/bin/exact\n");
      const targets = new Map([[31, script], [32, preparedExecFixture]]);
      let refused = false;
      const attempt = (operation: string): void => {
        if (phase === operation && !refused) {
          refused = true;
          throw new KernelReentrantEntryError(`test ${operation}`);
        }
      };
      const events: string[] = [];
      const cancel = vi.fn((_owner: number, target: number) => {
        attempt("cancel");
        expect(target).toBe(31);
        return 0;
      });
      const start = vi.fn(async () => { events.push("start"); return 0; });
      const discard = vi.fn();
      const commit = vi.fn((_target: number, _size: number, consumed: () => void) => {
        attempt("commit");
        consumed();
        events.push("commit");
        queueMicrotask(() => events.push("after-commit microtask"));
        return 0;
      });
      await expect(launchPreparedExecTarget({
        kernel: {
          execTargetSize: (_owner, target) => {
            attempt("size");
            return BigInt(targets.get(target)!.byteLength);
          },
          execTargetRead: (_owner, target, offset, destination) => {
            attempt("read");
            const bytes = targets.get(target)!;
            const start = Number(offset);
            const count = Math.min(destination.byteLength, bytes.byteLength - start);
            destination.set(bytes.subarray(start, start + count));
            return count;
          },
          execTargetCancel: cancel,
          // The kernel decides target 31 is the script; 32 is its interpreter.
          execTargetAdmit: (_owner, target) => {
            attempt("admit");
            return target === 31
              ? { kind: "script", interpreter: "/bin/exact" }
              : { kind: "program" };
          },
        },
        ownerPid: 7, pid: 7, callerTid: 7,
        diagnosticPath: "/bin/script", argv: ["script"], envp: [],
        expectedAbi: ABI_VERSION,
        prepareInitialTarget: () => { attempt("prepare"); return 31; },
        prepareInterpreterTarget: () => { attempt("interpreter"); return 32; },
        shareProgramImage,
        compileModule: bytes => WebAssembly.compile(bytes),
        commitTarget: commit,
      }, async () => ({ onCommitFailure: discard, startAfterCommit: start }))).resolves.toBe(0);
      expect(refused).toBe(true);
      expect(discard).not.toHaveBeenCalled();
      expect(start).toHaveBeenCalledOnce();
      expect(commit).toHaveBeenCalledTimes(phase === "commit" ? 2 : 1);
      expect(cancel).toHaveBeenCalledTimes(phase === "cancel" ? 2 : 1);
      expect(events).toEqual(["commit", "start", "after-commit microtask"]);
    },
  );

  it("reads exact short chunks and rejects an unsafe signed size with one cancel", async () => {
    const expected = Uint8Array.from([1, 2, 3, 4, 5]);
    const cancel = vi.fn(() => 0);
    const offsets: bigint[] = [];
    const kernel: PreparedExecKernel = {
      execTargetSize: () => BigInt(expected.byteLength),
      execTargetRead: (_ownerPid, _target, offset, destination) => {
        offsets.push(offset);
        const start = Number(offset);
        const count = Math.min(2, expected.byteLength - start);
        destination.set(expected.subarray(start, start + count));
        return count;
      },
      execTargetCancel: cancel,
      execTargetAdmit: () => ({ kind: "program" }),
    };

    await expect(readPreparedExecTarget(kernel, 7, 11)).resolves.toEqual(
      expected,
    );
    expect(offsets).toEqual([0n, 2n, 4n]);
    expect(cancel).not.toHaveBeenCalled();

    kernel.execTargetSize = () => BigInt(Number.MAX_SAFE_INTEGER) + 1n;
    await expect(readPreparedExecTarget(kernel, 7, 12)).rejects.toEqual(
      expect.objectContaining({
        name: "PreparedExecTargetError",
        errno: 75,
        targetCancelled: true,
      }),
    );
    expect(cancel).toHaveBeenCalledExactlyOnceWith(7, 12);
  });

  it("prepares only the shebang interpreter and keeps diagnosticPath display-only", async () => {
    const interpreter = new Uint8Array(
      preparedExecFixture,
    );
    const script = new TextEncoder().encode(
      "#!/bin/exact-interpreter --flag\necho must-not-launch\n",
    );
    const targets = new Map<number, Uint8Array>([
      [31, script],
      [32, interpreter],
    ]);
    const cancelled: number[] = [];
    const committed: number[] = [];
    const kernel: PreparedExecKernel = {
      execTargetSize: (_ownerPid, target) =>
        BigInt(targets.get(target)!.byteLength),
      execTargetRead: (_ownerPid, target, offset, destination) => {
        const bytes = targets.get(target)!;
        const start = Number(offset);
        const count = Math.min(destination.byteLength, bytes.byteLength - start);
        destination.set(bytes.subarray(start, start + count));
        return count;
      },
      execTargetCancel: (_ownerPid, target) => {
        cancelled.push(target);
        return 0;
      },
      // The kernel decides target 31 is the script; 32 is its interpreter.
      execTargetAdmit: (_ownerPid, target) =>
        target === 31
          ? { kind: "script", interpreter: "/bin/exact-interpreter", argument: "--flag" }
          : { kind: "program" },
    };

    const result = await launchPreparedExecTarget({
      kernel,
      ownerPid: 7,
      pid: 7,
      callerTid: 9,
      diagnosticPath: "/bin/script",
      argv: ["script", "argument"],
      envp: ["A=B"],
      expectedAbi: ABI_VERSION,
      shareProgramImage,
      compileModule: (bytes: ArrayBuffer) => WebAssembly.compile(bytes),
      prepareInitialTarget: () => 31,
      prepareInterpreterTarget: (path) => {
        expect(path).toBe("/bin/exact-interpreter");
        return 32;
      },
      commitTarget: (target, expectedSize) => {
        expect(expectedSize).toBe(interpreter.byteLength);
        committed.push(target);
        return 0;
      },
    }, async (request) => {
      expect(Reflect.has(request, "target")).toBe(false);
      expect(Reflect.has(request, "commit")).toBe(false);
      expect(request.argv).toEqual([
        "/bin/exact-interpreter",
        "--flag",
        "/bin/script",
        "argument",
      ]);
      expect(new Uint8Array(request.targetBytes)).toEqual(interpreter);
      request.diagnosticPath = "/attacker/replaced-display-text";
      expect(new Uint8Array(request.targetBytes)).toEqual(interpreter);
      return {
        onCommitFailure: () => {
          throw new Error("the successful commit was discarded");
        },
        startAfterCommit: async () => 0,
      };
    });

    expect(result).toBe(0);
    expect(cancelled).toEqual([31]);
    expect(committed).toEqual([32]);
  });

  describe("SDK group image", () => {
    // Exec target 41 is the grouped program; 51 is its SDK group image.
    function groupedLaunch(readImage: (destination: Uint8Array) => number, bindResult = 0) {
      const cancelled: number[] = [];
      const imagePaths: string[] = [];
      const bound: number[] = [];
      const image = new Uint8Array(64);
      const kernel: PreparedExecKernel = {
        execTargetSize: (_pid, target) =>
          BigInt(target === 51 ? image.byteLength : preparedExecFixture.byteLength),
        execTargetRead: (_pid, target, offset, destination) => {
          if (target === 51) return readImage(destination);
          const bytes = preparedExecFixture.subarray(Number(offset));
          const count = Math.min(destination.byteLength, bytes.byteLength);
          destination.set(bytes.subarray(0, count));
          return count;
        },
        execTargetCancel: (_pid, target) => {
          cancelled.push(target);
          return cancelled.filter(token => token === target).length === 1 ? 0 : -22;
        },
        execTargetAdmit: () => ({ kind: "program" }),
      };
      const callback = vi.fn(async () => -5);
      const launch = launchPreparedExecTarget({
        kernel,
        ownerPid: 7,
        pid: 7,
        callerTid: 9,
        diagnosticPath: "/usr/libexec/program",
        argv: ["program"],
        envp: [],
        expectedAbi: ABI_VERSION,
        shareProgramImage,
        compileModule: bytes => WebAssembly.compile(bytes),
        prepareInitialTarget: () => 41,
        // The launcher prepares the image through this same entry.
        prepareInterpreterTarget: () => 51,
        prepareImage: async (_target, bytes, prepare) => prepareSdkGroupImage(kernel, 7,
          sharedMemoryProgramPath(await memoryGroupSourceDigest(bytes)), path => {
          imagePaths.push(path);
          return prepare(path);
        }, token => {
          bound.push(token);
          return bindResult;
        }),
        commitTarget: () => {
          throw new Error("this launch must never reach commit");
        },
      }, callback);
      return { launch, cancelled, imagePaths, bound, callback };
    }

    it("surfaces the image read's ENOMEM and cancels each token once", async () => {
      // The kernel answers ENOMEM when its heap cannot hold the image (D6-1).
      // The read already cancels the image token, so a second cancel would
      // fail with EINVAL; that EINVAL used to replace the ENOMEM.
      const { launch, cancelled, imagePaths, bound, callback } = groupedLaunch(() => -12);
      await expect(launch).rejects.toMatchObject({
        name: "PreparedExecTargetError",
        errno: 12,
      });
      expect(imagePaths).toEqual([expect.stringMatching(
        /^\/usr\/libexec\/kandelo\/memory-group\/[0-9a-f]{64}\/program\.wasm$/,
      )]);
      expect(bound).toEqual([]);
      // The image once by its read, then the program by the launch.
      expect(cancelled).toEqual([51, 41]);
      expect(callback).not.toHaveBeenCalled();
    });

    it("surfaces a refused binding and still cancels each token once", async () => {
      const { launch, cancelled, bound } = groupedLaunch(destination => {
        destination.fill(0);
        return destination.byteLength;
      }, -8);
      await expect(launch).rejects.toMatchObject({ errno: 8 });
      expect(bound).toEqual([51]);
      expect(cancelled).toEqual([51, 41]);
    });
  });

  describe("admission the kernel decides", () => {
    // Imports `kernel.kernel_fork` with none of the fork instrumentation, so
    // the fork-artifact contract (still a host check) rejects it.
    const uninstrumentedForkCaller = new Uint8Array([
      0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
      0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f,
      0x02, 0x16, 0x01,
      0x06, ...new TextEncoder().encode("kernel"),
      0x0b, ...new TextEncoder().encode("kernel_fork"),
      0x00, 0x00,
    ]);

    function admissionLaunch(
      targets: Map<number, Uint8Array>,
      admit: (target: number) => ExecTargetAdmission,
      options: Partial<PreparedExecLaunchOptions> = {},
      identity?: ReturnType<NonNullable<PreparedExecKernel["execTargetContentIdentity"]>>,
    ) {
      const cancelled: number[] = [];
      const compiled: number[] = [];
      const callback = vi.fn(async () => -5);
      const kernel: PreparedExecKernel = {
        execTargetSize: (_pid, target) => BigInt(targets.get(target)!.byteLength),
        execTargetRead: (_pid, target, offset, destination) => {
          const bytes = targets.get(target)!.subarray(Number(offset));
          const count = Math.min(destination.byteLength, bytes.byteLength);
          destination.set(bytes.subarray(0, count));
          return count;
        },
        execTargetCancel: (_pid, target) => {
          cancelled.push(target);
          return 0;
        },
        execTargetAdmit: (_pid, target, abi) => {
          expect(abi).toBe(ABI_VERSION);
          return admit(target);
        },
        execTargetContentIdentity: () => identity,
      };
      const launch = launchPreparedExecTarget({
        kernel,
        ownerPid: 7,
        pid: 7,
        callerTid: 9,
        diagnosticPath: "/bin/program",
        argv: ["program"],
        envp: [],
        expectedAbi: ABI_VERSION,
        shareProgramImage,
        compileModule: async (bytes: ArrayBuffer) => {
          compiled.push(bytes.byteLength);
          return WebAssembly.compile(bytes);
        },
        prepareInitialTarget: () => 41,
        prepareInterpreterTarget: () => 42,
        commitTarget: () => {
          throw new Error("a refused target must never reach commit");
        },
        ...options,
      }, callback);
      return { launch, cancelled, compiled, callback };
    }

    it("refuses a target the kernel refuses, with ENOEXEC and one cancel", async () => {
      const { launch, cancelled, compiled, callback } = admissionLaunch(
        new Map([[41, preparedExecFixture]]),
        () => ({ kind: "refused", reason: "ABI 49, expected 50" }),
      );
      await expect(launch).rejects.toMatchObject({
        errno: 8,
        message: expect.stringContaining("ABI 49, expected 50"),
      });
      expect(cancelled).toEqual([41]);
      expect(compiled).toEqual([]);
      expect(callback).not.toHaveBeenCalled();
    });

    it("still applies the host fork-artifact contract the kernel does not judge yet", async () => {
      const { launch, cancelled, compiled, callback } = admissionLaunch(
        new Map([[41, uninstrumentedForkCaller]]),
        () => ({ kind: "program" }),
      );
      await expect(launch).rejects.toMatchObject({ errno: 8 });
      expect(cancelled).toEqual([41]);
      expect(compiled).toEqual([]);
      expect(callback).not.toHaveBeenCalled();
    });

    it("skips the host contract only for identified bytes that passed it in an ordinary launch", async () => {
      // The bytes fail the contract, so a launch that goes on did not check them.
      const targets = new Map([[41, uninstrumentedForkCaller]]);
      const program = (): ExecTargetAdmission => ({ kind: "program" });
      const identity = { kernel: {} as WebAssembly.Instance, version: 5n };
      const passed = vi.fn(() => true);
      const known = admissionLaunch(targets, program, { passedArtifactPolicy: passed }, identity);
      await expect(known.launch).resolves.toBe(-5);
      expect(passed).toHaveBeenCalledExactlyOnceWith(expect.any(ArrayBuffer), identity);
      expect(known.compiled).toEqual([uninstrumentedForkCaller.byteLength]);

      for (const [options, proof] of [
        [{ passedArtifactPolicy: () => false }, identity],
        [{ passedArtifactPolicy: () => true }, undefined],
        [{ passedArtifactPolicy: () => true, decideBackend: () => 3 }, identity],
        [{}, identity],
      ] as const) {
        const { launch, callback } = admissionLaunch(targets, program, options, proof);
        await expect(launch).rejects.toMatchObject({ errno: 8 });
        expect(callback).not.toHaveBeenCalled();
      }

      const refused = admissionLaunch(targets, () => ({ kind: "refused", reason: "changed" }),
        { passedArtifactPolicy: () => true }, identity);
      await expect(refused.launch).rejects.toMatchObject({ errno: 8, message: expect.stringContaining("changed") });
    });

    it("refuses an interpreter the kernel decides is itself a script", async () => {
      const { launch, cancelled, compiled, callback } = admissionLaunch(
        new Map([
          [41, new TextEncoder().encode("#!/bin/outer\n")],
          [42, new TextEncoder().encode("#!/bin/inner\n")],
        ]),
        (target) => ({ kind: "script", interpreter: target === 41 ? "/bin/outer" : "/bin/inner" }),
      );
      await expect(launch).rejects.toMatchObject({
        errno: 8,
        message: expect.stringContaining("itself a script"),
      });
      expect(cancelled).toEqual([41, 42]);
      expect(compiled).toEqual([]);
      expect(callback).not.toHaveBeenCalled();
    });

    it("waits out a busy kernel gate at every launch call instead of failing the exec", async () => {
      // Each call first finds the gate busy, which rejects without running it.
      const busy = new Set<string>();
      const contend = <T>(call: string, run: () => T): T => {
        if (!busy.has(call)) {
          busy.add(call);
          throw new KernelReentrantEntryError(call);
        }
        return run();
      };
      const targets = new Map([
        [41, new TextEncoder().encode("#!/bin/sh\n")],
        [42, preparedExecFixture],
      ]);
      const cancelled: number[] = [];
      const kernel: PreparedExecKernel = {
        execTargetSize: (_pid, target) =>
          contend(`size ${target}`, () => BigInt(targets.get(target)!.byteLength)),
        execTargetRead: (_pid, target, offset, destination) =>
          contend(`read ${target}@${offset}`, () => {
            const bytes = targets.get(target)!.subarray(Number(offset));
            const count = Math.min(destination.byteLength, bytes.byteLength);
            destination.set(bytes.subarray(0, count));
            return count;
          }),
        execTargetCancel: (_pid, target) =>
          contend(`cancel ${target}`, () => {
            cancelled.push(target);
            return 0;
          }),
        execTargetAdmit: (_pid, target) =>
          contend(`admit ${target}`, () =>
            target === 41 ? { kind: "script", interpreter: "/bin/sh" } : { kind: "program" }),
      };
      const callback = vi.fn(async () => -5);
      const launch = launchPreparedExecTarget({
        kernel,
        ownerPid: 7,
        pid: 7,
        callerTid: 9,
        diagnosticPath: "/bin/script",
        argv: ["script"],
        envp: [],
        expectedAbi: ABI_VERSION,
        shareProgramImage,
        compileModule: (bytes: ArrayBuffer) => WebAssembly.compile(bytes),
        prepareInitialTarget: () => contend("prepare initial", () => 41),
        prepareInterpreterTarget: () => contend("prepare interpreter", () => 42),
        commitTarget: () => {
          throw new Error("the callback refuses before commit");
        },
      }, callback);
      // The launch reaches the callback, which refuses it; each target was
      // released exactly once.
      await expect(launch).resolves.toBe(-5);
      expect(callback).toHaveBeenCalledWith(expect.objectContaining({
        argv: ["/bin/sh", "/bin/script"],
      }));
      expect(cancelled).toEqual([41, 42]);
      expect([...busy]).toEqual(expect.arrayContaining([
        "prepare initial", "size 41", "admit 41", "cancel 41",
        "prepare interpreter", "size 42", "admit 42", "cancel 42",
      ]));
    });

    it("decodes the kernel's admission record and refuses a malformed one", () => {
      const record = (bytes: number[]) => Uint8Array.from(bytes);
      expect(decodeExecTargetAdmission(record([0]))).toEqual({ kind: "program" });
      expect(decodeExecTargetAdmission(record([2, 0x61, 0x62]))).toEqual({
        kind: "refused",
        reason: "ab",
      });
      expect(decodeExecTargetAdmission(record([1, 1, 2, 0, 0, 0, 1, 0, 0, 0, 0x2f, 0x73, 0xdf])))
        .toEqual({ kind: "script", interpreter: "/s", argument: Uint8Array.of(0xdf) });
      expect(decodeExecTargetAdmission(record([1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0x2f, 0x73])))
        .toEqual({ kind: "script", interpreter: "/s" });
      expect(() => decodeExecTargetAdmission(record([1, 0, 9, 0, 0, 0, 0, 0, 0, 0])))
        .toThrow(/malformed/);
    });
  });

  it("cancels one precommit callback failure but never cancels after commit", async () => {
    const bytes = new Uint8Array(
      preparedExecFixture,
    );
    let nextTarget = 40;
    const cancel = vi.fn(() => 0);
    const kernel: PreparedExecKernel = {
      execTargetSize: () => BigInt(bytes.byteLength),
      execTargetRead: (_ownerPid, _target, offset, destination) => {
        const start = Number(offset);
        const count = Math.min(destination.byteLength, bytes.byteLength - start);
        destination.set(bytes.subarray(start, start + count));
        return count;
      },
      execTargetCancel: cancel,
      execTargetAdmit: () => ({ kind: "program" }),
    };
    const options = () => ({
      kernel,
      ownerPid: 7,
      pid: 7,
      callerTid: 7,
      diagnosticPath: "/bin/program",
      argv: ["program"],
      envp: [] as string[],
      expectedAbi: ABI_VERSION,
      shareProgramImage,
      compileModule: (bytes: ArrayBuffer) => WebAssembly.compile(bytes),
      prepareInitialTarget: () => nextTarget++,
      prepareInterpreterTarget: () => {
        throw new Error("not a script");
      },
      commitTarget: vi.fn(() => 0),
    });

    await expect(
      launchPreparedExecTarget(options(), async () => -12),
    ).resolves.toBe(-12);
    expect(cancel).toHaveBeenCalledExactlyOnceWith(7, 40);

    await expect(
      launchPreparedExecTarget(options(), async () => {
        throw new Error("replacement memory preflight failed");
      }),
    ).rejects.toThrow("replacement memory preflight failed");
    expect(cancel).toHaveBeenNthCalledWith(2, 7, 41);

    await expect(
      launchPreparedExecTarget(options(), async () => ({
        onCommitFailure: () => {
          throw new Error("the successful commit was discarded");
        },
        startAfterCommit: async () => {
          throw new Error("replacement Worker constructor failed");
        },
      })),
    ).rejects.toThrow("replacement Worker constructor failed");
    expect(cancel).toHaveBeenCalledTimes(2);
  });

  it("cancels a target only when a thrown commit never consumed it", async () => {
    const bytes = new Uint8Array(
      preparedExecFixture,
    );
    const cancel = vi.fn(() => 0);
    const kernel: PreparedExecKernel = {
      execTargetSize: () => BigInt(bytes.byteLength),
      execTargetRead: (_ownerPid, _target, offset, destination) => {
        const start = Number(offset);
        const count = Math.min(destination.byteLength, bytes.byteLength - start);
        destination.set(bytes.subarray(start, start + count));
        return count;
      },
      execTargetCancel: cancel,
      execTargetAdmit: () => ({ kind: "program" }),
    };
    const launch = (
      target: number,
      commitTarget: (
        target: number,
        expectedSize: number,
        markTargetConsumed: () => void,
      ) => number,
    ) => launchPreparedExecTarget({
      kernel,
      ownerPid: 7,
      pid: 7,
      callerTid: 7,
      diagnosticPath: "/bin/program",
      argv: ["program"],
      envp: [],
      expectedAbi: ABI_VERSION,
      shareProgramImage,
      compileModule: (bytes: ArrayBuffer) => WebAssembly.compile(bytes),
      prepareInitialTarget: () => target,
      prepareInterpreterTarget: () => {
        throw new Error("not a script");
      },
      commitTarget,
    }, async () => ({
      onCommitFailure: vi.fn(),
      startAfterCommit: vi.fn(async () => 0),
    }));

    await expect(launch(42, () => {
      throw new Error("kernel entry was busy");
    })).rejects.toThrow("kernel entry was busy");
    expect(cancel).toHaveBeenCalledExactlyOnceWith(7, 42);

    await expect(launch(43, (_target, _size, markTargetConsumed) => {
      markTargetConsumed();
      throw new Error("host import threw after Rust consumed the target");
    })).rejects.toThrow("host import threw after Rust consumed the target");
    expect(cancel).toHaveBeenCalledTimes(1);
    const consumedFailure = new KernelReentrantEntryError("consumed target");
    const consumedCommit = vi.fn((_target: number, _size: number, markTargetConsumed: () => void) => {
      markTargetConsumed();
      throw consumedFailure;
    });
    await expect(launch(44, consumedCommit)).rejects.toBe(consumedFailure);
    expect(consumedCommit).toHaveBeenCalledOnce();
    expect(cancel).toHaveBeenCalledTimes(1);
  });

  it("does not lend commit authority to a callback-queued microtask", async () => {
    const bytes = new Uint8Array(
      preparedExecFixture,
    );
    const events: string[] = [];
    const cancel = vi.fn(() => {
      events.push("cancel");
      return 0;
    });
    const commitTarget = vi.fn(() => {
      events.push("kernel-commit");
      return 0;
    });
    let escapedCommit: (() => number) | undefined;
    const launch = launchPreparedExecTarget({
      kernel: {
        execTargetSize: () => BigInt(bytes.byteLength),
        execTargetRead: (_ownerPid, _target, offset, destination) => {
          const start = Number(offset);
          const count = Math.min(
            destination.byteLength,
            bytes.byteLength - start,
          );
          destination.set(bytes.subarray(start, start + count));
          return count;
        },
        execTargetCancel: cancel,
        execTargetAdmit: () => ({ kind: "program" }),
      },
      ownerPid: 7,
      pid: 7,
      callerTid: 7,
      diagnosticPath: "/bin/program",
      argv: ["program"],
      envp: [],
      expectedAbi: ABI_VERSION,
      shareProgramImage,
      compileModule: (bytes: ArrayBuffer) => WebAssembly.compile(bytes),
      prepareInitialTarget: () => 51,
      prepareInterpreterTarget: () => {
        throw new Error("not a script");
      },
      commitTarget,
    }, async (request) => {
      escapedCommit = Reflect.get(request, "commit") as
        | (() => number)
        | undefined;
      queueMicrotask(() => {
        events.push(
          escapedCommit
            ? `queued-commit:${escapedCommit()}`
            : "queued-commit:absent",
        );
      });
      return -12;
    }).then((result) => {
      events.push("settled");
      return result;
    });

    await expect(launch).resolves.toBe(-12);
    expect(events).toEqual(["queued-commit:absent", "cancel", "settled"]);
    expect(escapedCommit).toBeUndefined();
    expect(cancel).toHaveBeenCalledExactlyOnceWith(7, 51);
    expect(commitTarget).not.toHaveBeenCalled();
  });

  it("allows only one kernel commit before one postcommit start", async () => {
    const bytes = new Uint8Array(
      preparedExecFixture,
    );
    const cancel = vi.fn(() => 0);
    const events: string[] = [];
    const commitTarget = vi.fn(() => {
      events.push("commit");
      return 0;
    });
    const onCommitFailure = vi.fn();
    const startAfterCommit = vi.fn(async () => {
      events.push("start");
      return 0;
    });

    await expect(launchPreparedExecTarget({
      kernel: {
        execTargetSize: () => BigInt(bytes.byteLength),
        execTargetRead: (_ownerPid, _target, offset, destination) => {
          const start = Number(offset);
          const count = Math.min(
            destination.byteLength,
            bytes.byteLength - start,
          );
          destination.set(bytes.subarray(start, start + count));
          return count;
        },
        execTargetCancel: cancel,
        execTargetAdmit: () => ({ kind: "program" }),
      },
      ownerPid: 7,
      pid: 7,
      callerTid: 7,
      diagnosticPath: "/bin/program",
      argv: ["program"],
      envp: [],
      expectedAbi: ABI_VERSION,
      shareProgramImage,
      compileModule: (bytes: ArrayBuffer) => WebAssembly.compile(bytes),
      prepareInitialTarget: () => 52,
      prepareInterpreterTarget: () => {
        throw new Error("not a script");
      },
      commitTarget,
    }, async () => ({ onCommitFailure, startAfterCommit }))).resolves.toBe(0);

    expect(commitTarget).toHaveBeenCalledExactlyOnceWith(
      52,
      bytes.byteLength,
      expect.any(Function),
    );
    expect(startAfterCommit).toHaveBeenCalledOnce();
    expect(onCommitFailure).not.toHaveBeenCalled();
    expect(cancel).not.toHaveBeenCalled();
    expect(events).toEqual(["commit", "start"]);
  });

  it("discards one replacement plan after one rejected kernel commit", async () => {
    const bytes = new Uint8Array(
      preparedExecFixture,
    );
    const cancel = vi.fn(() => 0);
    const commitTarget = vi.fn(() => -3);
    const onCommitFailure = vi.fn();
    const startAfterCommit = vi.fn(async () => 0);

    await expect(launchPreparedExecTarget({
      kernel: {
        execTargetSize: () => BigInt(bytes.byteLength),
        execTargetRead: (_ownerPid, _target, offset, destination) => {
          const start = Number(offset);
          const count = Math.min(
            destination.byteLength,
            bytes.byteLength - start,
          );
          destination.set(bytes.subarray(start, start + count));
          return count;
        },
        execTargetCancel: cancel,
        execTargetAdmit: () => ({ kind: "program" }),
      },
      ownerPid: 7,
      pid: 7,
      callerTid: 7,
      diagnosticPath: "/bin/program",
      argv: ["program"],
      envp: [],
      expectedAbi: ABI_VERSION,
      shareProgramImage,
      compileModule: (bytes: ArrayBuffer) => WebAssembly.compile(bytes),
      prepareInitialTarget: () => 53,
      prepareInterpreterTarget: () => {
        throw new Error("not a script");
      },
      commitTarget,
    }, async () => ({ onCommitFailure, startAfterCommit }))).resolves.toBe(-3);

    expect(commitTarget).toHaveBeenCalledExactlyOnceWith(
      53,
      bytes.byteLength,
      expect.any(Function),
    );
    expect(onCommitFailure).toHaveBeenCalledExactlyOnceWith(-3);
    expect(startAfterCommit).not.toHaveBeenCalled();
    expect(cancel).not.toHaveBeenCalled();
  });
});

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

  it("retires a signal-dead image without replacing its status after async exec failure", async () => {
    const memory = new WebAssembly.Memory({
      initial: Math.ceil(CH_TOTAL_SIZE / 65536),
      maximum: Math.ceil(CH_TOTAL_SIZE / 65536),
      shared: true,
    });
    const channel = createChannel(7, memory, 0);
    const pathPtr = 0x100;
    new Uint8Array(memory.buffer).set(
      new TextEncoder().encode("/bin/missing\0"),
      pathPtr,
    );
    let finishExec!: (result: number) => void;
    const launched = new Promise<number>((resolve) => {
      finishExec = resolve;
    });
    const getProcessExitSignal = vi.fn(() => 11);
    const onExit = vi.fn();
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 8 });
    const worker = createWorker({
      processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
      callbacks: {
        onExec: vi.fn(() => launched),
        onExit,
      },
      kernelInstance: {
        exports: {
          kernel_get_process_exit_signal: getProcessExitSignal,
          ...preparedExecExports(kernelMemory),
        },
      },
      kernelMemory,
      kernelAbiVersion: ABI_VERSION,
    });

    writeChannelSyscall(
      channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE,
      [pathPtr, 0, 0],
    );
    worker.handleSyscall(channel);
    await flushMicrotasksUntil(
      () => worker.callbacks.onExec.mock.calls.length === 1,
      "exec callback did not start",
    );
    finishExec(-3);
    await flushMicrotasksUntil(
      () => onExit.mock.calls.length === 1,
      "signal-dead exec image did not publish exit",
    );

    expect(getProcessExitSignal).toHaveBeenCalledWith(7);
    expect(onExit).toHaveBeenCalledWith(7, 139);
    expect(worker.hostReaped.has(7)).toBe(true);
    expect(readChannelStatus(channel)).toBe(CHANNEL_STATUS_COMPLETE);
    expect(new DataView(memory.buffer, channel.channelOffset).getUint32(CH_SIG_SIGNUM, true)).toBe(9);
  });

  it("does not wake a normally reaped image after async exec failure", async () => {
    const memory = new WebAssembly.Memory({
      initial: 1,
      maximum: 1,
      shared: true,
    });
    const channel = createChannel(7, memory, 0);
    const pathPtr = 0x100;
    new Uint8Array(memory.buffer).set(
      new TextEncoder().encode("/bin/missing\0"),
      pathPtr,
    );
    let finishExec!: (result: number) => void;
    const launched = new Promise<number>((resolve) => {
      finishExec = resolve;
    });
    const getProcessExitSignal = vi.fn(() => 0);
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 8 });
    const worker = createWorker({
      processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
      callbacks: { onExec: vi.fn(() => launched) },
      kernelInstance: {
        exports: {
          kernel_get_process_exit_signal: getProcessExitSignal,
          ...preparedExecExports(kernelMemory),
        },
      },
      kernelMemory,
      kernelAbiVersion: ABI_VERSION,
    });

    writeChannelSyscall(
      channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE,
      [pathPtr, 0, 0],
    );
    worker.handleSyscall(channel);
    await flushMicrotasksUntil(
      () => worker.callbacks.onExec.mock.calls.length === 1,
      "exec callback did not start",
    );
    worker.hostReaped.add(7);
    getProcessExitSignal.mockClear();
    finishExec(-3);
    await flushMicrotasks();

    expect(getProcessExitSignal).not.toHaveBeenCalled();
    expect(readChannelStatus(channel)).toBe(CHANNEL_STATUS_PENDING);
  });

  it("does not retry a spawn whose parent channel retired while its target was fetched", async () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const channel = createChannel(7, memory, 0);
    const path = new TextEncoder().encode("/bin/child");
    new Uint8Array(memory.buffer).set(path, 0x100);
    // The kernel reports the lazily fetched target is still arriving.
    const kernelSpawn = vi.fn(() => -11);
    const onSpawn = vi.fn(async () => 0);
    const worker = createWorker({
      processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
      callbacks: { onSpawn },
      kernelInstance: {
        exports: { kernel_spawn_process: kernelSpawn },
      },
    });

    writeChannelSyscall(
      channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      [0x100, path.length, 0x200, 40, 0, 0],
    );
    worker.handleSyscall(channel);
    expect(kernelSpawn).toHaveBeenCalledOnce();
    worker.processes.get(7).channels = [];
    await new Promise((resolve) => setTimeout(resolve, 30));
    await flushMicrotasks();

    expect(kernelSpawn).toHaveBeenCalledOnce();
    expect(onSpawn).not.toHaveBeenCalled();
    expect(readChannelStatus(channel)).toBe(CHANNEL_STATUS_PENDING);
  });

  it("retries a spawn once its lazily fetched target arrives", async () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const channel = createChannel(7, memory, 0);
    const path = new TextEncoder().encode("/bin/child");
    new Uint8Array(memory.buffer).set(path, 0x100);
    const kernelSpawn = vi.fn()
      .mockReturnValueOnce(-11)
      .mockReturnValueOnce(-11)
      .mockReturnValue(-2);
    const worker = createWorker({
      processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
      callbacks: { onSpawn: vi.fn(async () => 0) },
      kernelInstance: {
        exports: { kernel_spawn_process: kernelSpawn },
      },
    });

    writeChannelSyscall(
      channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      [0x100, path.length, 0x200, 40, 0, 0],
    );
    worker.handleSyscall(channel);
    await flushMicrotasksUntil(
      () => readChannelStatus(channel) !== CHANNEL_STATUS_PENDING,
      "spawn retry never completed",
      5_000,
    );
    expect(kernelSpawn).toHaveBeenCalledTimes(3);
    // Guest addresses and lengths go to the kernel as-is; nothing is copied.
    expect(kernelSpawn).toHaveBeenLastCalledWith(
      7,
      expect.any(Number),
      0x100n,
      path.length,
      0x200n,
      40,
    );
    expect(readChannelCompletion(channel)).toEqual({
      status: CHANNEL_STATUS_COMPLETE,
      returnValue: -1,
      errno: 2,
    });
  });

  it("rejects an unlaunchable spawn before creating a child or applying file actions", async () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const channel = createChannel(7, memory, 0);
    const bytes = new Uint8Array(memory.buffer);
    const pathPtr = 0x100;
    const path = new TextEncoder().encode("/bin/malformed");
    bytes.set(path, pathPtr);
    const blobPtr = 0x200;
    bytes.fill(0, blobPtr, blobPtr + 40);
    // The kernel refuses the target before it creates a child.
    const kernelSpawn = vi.fn(() => -8);
    const onSpawn = vi.fn(async () => 0);
    const worker = createWorker({
      processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
      callbacks: { onSpawn },
      kernelInstance: {
        exports: { kernel_spawn_process: kernelSpawn },
      },
    });

    writeChannelSyscall(
      channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      [pathPtr, path.length, blobPtr, 40, 0, 0],
    );
    worker.handleSyscall(channel);
    await flushMicrotasksUntil(
      () => readChannelStatus(channel) !== CHANNEL_STATUS_PENDING,
      "unlaunchable spawn did not complete",
    );

    expect(kernelSpawn).toHaveBeenCalledOnce();
    expect(onSpawn).not.toHaveBeenCalled();
    expect(readChannelCompletion(channel)).toEqual({
      status: CHANNEL_STATUS_COMPLETE,
      returnValue: -1,
      errno: 8,
    });
  });

  it("launches the spawn child with the exact argv and environment bytes from the kernel", async () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const channel = createChannel(7, memory, 0);
    const path = new TextEncoder().encode("/bin/child");
    new Uint8Array(memory.buffer).set(path, 0x100);
    const kernelMemory = new WebAssembly.Memory({ initial: 2 });
    const vectors = [
      [new TextEncoder().encode("child"), Uint8Array.of(0xdf, 0xff)],
      [Uint8Array.of(65, 61, 0x80)],
    ];
    const onSpawn = vi.fn(() => new Promise<number>(() => {}));
    const worker = createWorker({
      processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
      callbacks: { onSpawn },
      kernelMemory,
      kernelInstance: {
        exports: {
          kernel_spawn_process: () => 100,
          kernel_process_metadata_read: (
            pid: number,
            kind: number,
            index: number,
            out: number,
          ) => {
            expect(pid).toBe(100);
            const bytes = vectors[kind]?.[index];
            if (bytes === undefined) return -22;
            new Uint8Array(kernelMemory.buffer).set(bytes, out);
            return bytes.byteLength;
          },
        },
      },
    });

    writeChannelSyscall(
      channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      [0x100, path.length, 0x200, 40, 0, 0],
    );
    worker.handleSyscall(channel);
    await flushMicrotasksUntil(() => onSpawn.mock.calls.length === 1, "child was not launched");
    expect(onSpawn).toHaveBeenCalledWith(
      7,
      100,
      expect.objectContaining({ argv: vectors[0] }),
      vectors[1],
    );
  });

  it("launches a script's interpreter while another process's syscall waits for the gate", async () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const channel = createChannel(7, memory, 0);
    const otherMemory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const otherChannel = createChannel(8, otherMemory, 0);
    const path = new TextEncoder().encode("/bin/script");
    new Uint8Array(memory.buffer).set(path, 0x100);
    const kernelMemory = new WebAssembly.Memory({ initial: 4, maximum: 8 });
    const script = new TextEncoder().encode("#!/bin/sh\n");
    const targets = new Map([[41, script], [42, preparedExecFixture]]);
    const prepare = vi.fn().mockReturnValueOnce(41).mockReturnValueOnce(42);
    const onSpawn = vi.fn(() => new Promise<number>(() => {}));
    let worker: any;
    worker = createWorker({
      processes: new Map([
        [7, { channels: [channel], memory, source: memory }],
        [8, { channels: [otherChannel], memory: otherMemory, source: otherMemory }],
      ]),
      callbacks: { onSpawn },
      kernelMemory,
      kernelInstance: {
        exports: {
          kernel_spawn_process: () => 100,
          kernel_handle_channel: vi.fn(() => 0),
          kernel_spawn_exec_target_prepare: prepare,
          kernel_exec_target_size: (_pid: number, target: number) =>
            BigInt(targets.get(target)!.byteLength),
          kernel_exec_target_read: (
            _pid: number,
            target: number,
            offsetLo: number,
            _offsetHi: number,
            destination: number,
            capacity: number,
          ) => {
            const bytes = targets.get(target)!.subarray(offsetLo);
            const count = Math.min(capacity, bytes.byteLength);
            new Uint8Array(kernelMemory.buffer, destination, count).set(bytes.subarray(0, count));
            return count;
          },
          kernel_exec_target_admit: (_pid: number, target: number, _abi: number, out: number) => {
            const record = target === 41
              ? [1, 0, 7, 0, 0, 0, 0, 0, 0, 0, ...new TextEncoder().encode("/bin/sh")]
              : [0];
            new Uint8Array(kernelMemory.buffer).set(record, out);
            return record.length;
          },
          // Another process's syscall arrives while the script's token is
          // being released, so the gate has queued work when the
          // interpreter is prepared.
          kernel_exec_target_cancel: vi.fn(() => {
            writeChannelSyscall(otherChannel, 20, [0, 0, 0, 0, 0, 0]);
            worker.handleSyscall(otherChannel);
            return 0;
          }),
        },
      },
    });

    writeChannelSyscall(
      channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      [0x100, path.length, 0x200, 40, 0, 0],
    );
    worker.handleSyscall(channel);
    await flushMicrotasksUntil(
      () => onSpawn.mock.calls.length === 1 || readChannelStatus(channel) !== CHANNEL_STATUS_PENDING,
      "script spawn neither launched nor completed",
      5_000,
    );
    expect(readChannelStatus(channel)).toBe(CHANNEL_STATUS_PENDING);
    expect(onSpawn).toHaveBeenCalledWith(
      7,
      100,
      expect.objectContaining({ argv: ["/bin/sh", "/bin/script"] }),
      [],
    );
    // Each target was prepared once: contention never queued a second one.
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(prepare).toHaveBeenCalledTimes(2);
  });

  it("rejects an exec-target call on a busy gate without queuing it for later", async () => {
    const prepare = vi.fn(() => 41);
    const cancel = vi.fn(() => 0);
    const size = vi.fn(() => 8n);
    const read = vi.fn(() => 0);
    const admit = vi.fn(() => 1);
    const execPrepare = vi.fn(() => 41);
    let contended: unknown[] = [];
    let worker: any;
    worker = createWorker({
      kernelInstance: {
        exports: {
          kernel_spawn_exec_target_prepare: prepare,
          kernel_exec_target_cancel: cancel,
          kernel_exec_target_size: size,
          kernel_exec_target_read: read,
          kernel_exec_target_admit: admit,
          kernel_exec_target_prepare: execPrepare,
          // Any export holding the gate: the calls below arrive meanwhile.
          kernel_drain_wakeup_events: () => {
            if (contended.length > 0) return 0;
            contended = [
              () => worker.spawnExecTargetPrepare(7, 100, "/bin/sh"),
              () => worker.execTargetCancel(100, 41),
              () => worker.execTargetSize(100, 41),
              () => worker.execTargetRead(100, 41, 0n, new Uint8Array(8)),
              () => worker.execTargetAdmit(100, 41, ABI_VERSION),
              () => worker.execTargetPrepare(7, 7, -100, "/bin/sh", 0),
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
    expect(contended).toEqual(Array(6).fill(expect.any(KernelReentrantEntryError)));
    // A queued prepare would retain a token its caller already gave up on.
    for (const call of [prepare, cancel, size, read, admit, execPrepare]) {
      expect(call.mock.calls.length).toBe(0);
    }
  });

  it("rolls back the spawn child when its argv cannot be read back", async () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const channel = createChannel(7, memory, 0);
    const path = new TextEncoder().encode("/bin/child");
    new Uint8Array(memory.buffer).set(path, 0x100);
    const removeProcess = vi.fn();
    const onSpawn = vi.fn(async () => 0);
    const worker = createWorker({
      processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
      callbacks: { onSpawn },
      kernelInstance: {
        exports: {
          kernel_spawn_process: () => 100,
          kernel_process_metadata_read: () => -34,
          kernel_remove_process: removeProcess,
        },
      },
    });

    writeChannelSyscall(
      channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      [0x100, path.length, 0x200, 40, 0, 0],
    );
    worker.handleSyscall(channel);
    await flushMicrotasksUntil(
      () => readChannelStatus(channel) !== CHANNEL_STATUS_PENDING,
      "spawn did not complete",
    );
    expect(onSpawn).not.toHaveBeenCalled();
    expect(removeProcess).toHaveBeenCalledExactlyOnceWith(100);
    expect(readChannelCompletion(channel)).toEqual({
      status: CHANNEL_STATUS_COMPLETE,
      returnValue: -1,
      errno: 34,
    });
  });

  it("removes a hidden spawn child when async completion loses its parent", async () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const channel = createChannel(7, memory, 0);
    const pathPtr = 0x100;
    const path = new TextEncoder().encode("/bin/child");
    new Uint8Array(memory.buffer).set(path, pathPtr);
    const blobPtr = 0x200;
    new Uint8Array(memory.buffer).fill(0, blobPtr, blobPtr + 40);
    let finishSpawn!: (result: number) => void;
    const spawned = new Promise<number>((resolve) => {
      finishSpawn = resolve;
    });
    const kernelSpawn = vi.fn(() => 100);
    const publishSpawnChild = vi.fn(() => -10);
    const removeProcess = vi.fn();
    const onSpawn = vi.fn(() => spawned);
    const program = resolvedProgram();
    const worker = createWorker({
      processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
      callbacks: {
        onSpawn,
      },
      kernelMemory: new WebAssembly.Memory({ initial: 2 }),
      kernelInstance: {
        exports: {
          kernel_spawn_process: kernelSpawn,
          kernel_publish_spawn_child: publishSpawnChild,
          kernel_remove_process: removeProcess,
        },
      },
    });

    writeChannelSyscall(
      channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      [pathPtr, path.length, blobPtr, 40, 0, 0],
    );
    worker.handleSyscall(channel);
    // The final target's module lookup hashes the bytes with WebCrypto, which
    // settles on a later task than the kernel spawn itself.
    await flushMicrotasksUntil(
      () => onSpawn.mock.calls.length === 1,
      "spawn child was not launched after candidate compilation",
    );
    expect(
      kernelSpawn,
      JSON.stringify(readChannelCompletion(channel)),
    ).toHaveBeenCalledOnce();
    expect(onSpawn).toHaveBeenCalledOnce();
    // Spawn launches the kernel's one shared copy of the image (#2109).
    expect(onSpawn).toHaveBeenCalledWith(7, 100, {
      ...program,
      programBytes: expect.any(SharedArrayBuffer),
    }, []);
    const launched = (onSpawn.mock.calls[0] as unknown[])[2] as { programBytes: SharedArrayBuffer };
    expect(new Uint8Array(launched.programBytes)).toEqual(new Uint8Array(program.programBytes));
    worker.processes.get(7).channels = [];
    finishSpawn(0);
    await flushMicrotasks();

    expect(kernelSpawn).toHaveBeenCalled();
    expect(publishSpawnChild).not.toHaveBeenCalled();
    expect(removeProcess).toHaveBeenCalledExactlyOnceWith(100);
    expect(readChannelStatus(channel)).toBe(CHANNEL_STATUS_PENDING);
  });

  it("installs spawn-child listener mirrors before async worker launch", async () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const channel = createChannel(7, memory, 0);
    const pathPtr = 0x100;
    const path = new TextEncoder().encode("/bin/child");
    new Uint8Array(memory.buffer).set(path, pathPtr);
    const blobPtr = 0x200;
    new Uint8Array(memory.buffer).fill(0, blobPtr, blobPtr + 40);
    let finishSpawn!: (result: number) => void;
    const spawned = new Promise<number>((resolve) => {
      finishSpawn = resolve;
    });
    const close = vi.fn();
    const listener = {
      server: { close },
      pid: 7,
      port: 8080,
      connections: new Set(),
    };
    const kernelMemory = new WebAssembly.Memory({ initial: 2 });
    const worker = createWorker({
      processes: new Map([[7, { channels: [channel], memory, source: memory }]]),
      callbacks: {
        onSpawn: vi.fn(() => spawned),
      },
      kernelMemory,
      kernelInstance: {
        exports: {
          kernel_spawn_process: () => 100,
          kernel_remove_process: vi.fn(),
          // Registration hands the kernel the child's data model.
          kernel_set_process_pointer_width: () => 0,
          kernel_get_fd_accept_wake_idx: (_pid: number, fd: number) =>
            fd === 4 ? 41 : -1,
          kernel_find_listener_fd_by_accept_wake:
            (_pid: number, wakeIdx: number) => wakeIdx === 41 ? 4 : -1,
          kernel_pick_tcp_listener_target: (
            _port: number,
            _excludePid: number,
            outPtr: number,
            outCapacity: number,
          ) => {
            if (outCapacity !== 8) return -22;
            const view = new DataView(kernelMemory.buffer, outPtr, outCapacity);
            view.setUint32(0, 100, true);
            view.setInt32(4, 4, true);
            return 1;
          },
        },
      },
      tcpListenerTargets: new Map([[8080, [{
        pid: 7,
        fd: 4,
        acceptWakeIdx: 41,
      }]]]),
      tcpListenerRRIndex: new Map([[8080, 0]]),
      tcpListeners: new Map([["7:4", listener]]),
    });

    writeChannelSyscall(
      channel,
      HOST_INTERCEPTED_SYSCALLS.SYS_SPAWN,
      [pathPtr, path.length, blobPtr, 40, 0, 0],
    );
    worker.handleSyscall(channel);
    await flushMicrotasksUntil(
      () => worker.callbacks.onSpawn.mock.calls.length === 1,
      "spawn worker launch did not begin after candidate compilation",
    );
    expect(
      worker.callbacks.onSpawn,
      JSON.stringify(readChannelCompletion(channel)),
    ).toHaveBeenCalledOnce();

    expect(worker.tcpListenerTargets.get(8080)).toContainEqual({
      pid: 100,
      fd: 4,
      acceptWakeIdx: 41,
    });
    worker.cleanupTcpListeners(7);
    expect(close).not.toHaveBeenCalled();
    expect(worker.pickListenerTarget(8080)).toEqual({ pid: 100, fd: 4 });

    const childMemory = new WebAssembly.Memory({
      initial: 1,
      maximum: 1,
      shared: true,
    });
    worker.registerProcess(100, childMemory, [0]);
    expect(worker.pickListenerTarget(8080)).toEqual({ pid: 100, fd: 4 });

    finishSpawn(0);
    await flushMicrotasks();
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

  it("reads long exec metadata without truncation and rejects oversized entries", () => {
    const memory = new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });
    const bytes = new Uint8Array(memory.buffer);
    const view = new DataView(memory.buffer);
    const arrayPtr = 0x100;
    const stringPtr = 0x1000;
    view.setUint32(arrayPtr, stringPtr, true);
    view.setUint32(arrayPtr + 4, 0, true);
    bytes.fill("a".charCodeAt(0), stringPtr, stringPtr + 5000);
    bytes[stringPtr + 5000] = 0;
    const worker = createWorker({});

    const parsed = worker.readMetadataVectorFromProcess(captureProcessRead(memory), arrayPtr, 4);
    expect(parsed).toEqual({ values: [new Uint8Array(5000).fill(97)] });

    bytes.fill("b".charCodeAt(0), stringPtr, stringPtr + 65_537);
    bytes[stringPtr + 65_537] = 0;
    expect(worker.readMetadataVectorFromProcess(captureProcessRead(memory), arrayPtr, 4)).toEqual({ errno: 7 });
  });

  it("accepts a pointer array whose terminator follows 1024 entries", () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    const bytes = new Uint8Array(memory.buffer);
    const view = new DataView(memory.buffer);
    const arrayPtr = 0x100;
    const stringPtr = 0x2000;
    bytes[stringPtr] = "x".charCodeAt(0);
    bytes[stringPtr + 1] = 0;
    for (let i = 0; i < 1024; i++) {
      view.setUint32(arrayPtr + i * 4, stringPtr, true);
    }
    view.setUint32(arrayPtr + 1024 * 4, 0, true);
    const worker = createWorker({});

    const parsed = worker.readMetadataVectorFromProcess(captureProcessRead(memory), arrayPtr, 4);
    expect("values" in parsed && parsed.values).toHaveLength(1024);
  });

  it.each([4, 8] as const)(
    "accepts exactly the wasm%s startup argv count and rejects one more",
    (pointerWidth) => {
      const memory = new WebAssembly.Memory({
        initial: 2,
        maximum: 2,
        shared: true,
      });
      const bytes = new Uint8Array(memory.buffer);
      const view = new DataView(memory.buffer);
      const arrayPtr = 0x1000;
      const stringPtr = 0xa000;
      bytes[stringPtr] = 0;
      const setPointer = (index: number, value: number) => {
        const offset = arrayPtr + index * pointerWidth;
        if (pointerWidth === 8) {
          view.setBigUint64(offset, BigInt(value), true);
        } else {
          view.setUint32(offset, value, true);
        }
      };
      for (let index = 0; index < PROCESS_STARTUP_MAX_ARGV_COUNT; index++) {
        setPointer(index, stringPtr);
      }
      setPointer(PROCESS_STARTUP_MAX_ARGV_COUNT, 0);
      const worker = createWorker({});

      const exact = worker.readMetadataVectorFromProcess(
        captureProcessRead(memory),
        arrayPtr,
        pointerWidth,
        PROCESS_STARTUP_MAX_ARGV_COUNT,
      );
      expect("values" in exact && exact.values)
        .toHaveLength(PROCESS_STARTUP_MAX_ARGV_COUNT);

      setPointer(PROCESS_STARTUP_MAX_ARGV_COUNT, stringPtr);
      expect(
        worker.readMetadataVectorFromProcess(
          captureProcessRead(memory),
          arrayPtr,
          pointerWidth,
          PROCESS_STARTUP_MAX_ARGV_COUNT,
        ),
      ).toEqual({ errno: 7 });
    },
  );

  it.each([4, 8] as const)(
    "rejects wasm%s exec argv count overflow before launching a replacement",
    (pointerWidth) => {
      const memory = new WebAssembly.Memory({
        initial: 2,
        maximum: 2,
        shared: true,
      });
      const channel = createChannel(7, memory, 0);
      const bytes = new Uint8Array(memory.buffer);
      const view = new DataView(memory.buffer);
      const pathPtr = 0x800;
      const arrayPtr = 0x1000;
      const stringPtr = 0xa000;
      bytes.set(new TextEncoder().encode("/bin/next\0"), pathPtr);
      bytes[stringPtr] = 0;
      for (
        let index = 0;
        index <= PROCESS_STARTUP_MAX_ARGV_COUNT;
        index++
      ) {
        const offset = arrayPtr + index * pointerWidth;
        if (pointerWidth === 8) {
          view.setBigUint64(offset, BigInt(stringPtr), true);
        } else {
          view.setUint32(offset, stringPtr, true);
        }
      }
      const onExec = vi.fn(async () => 0);
      const worker = createWorker({
        processes: new Map([[
          7,
          { channels: [channel], memory, source: memory, ptrWidth: pointerWidth },
        ]]),
        callbacks: { onExec },
      });

      writeChannelSyscall(
        channel,
        HOST_INTERCEPTED_SYSCALLS.SYS_EXECVE,
        [pathPtr, arrayPtr, 0],
      );
      worker.handleSyscall(channel);

      expect(onExec).not.toHaveBeenCalled();
      expect(readChannelCompletion(channel)).toEqual({
        status: CHANNEL_STATUS_COMPLETE,
        returnValue: -1,
        errno: 7,
      });
    },
  );

  it("rejects overlong or inaccessible exec paths instead of truncating them", () => {
    const memory = new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });
    const bytes = new Uint8Array(memory.buffer);
    const pathPtr = 0x1000;
    const worker = createWorker({});

    bytes.fill("a".charCodeAt(0), pathPtr, pathPtr + 4095);
    bytes[pathPtr + 4095] = 0;
    expect(worker.readExecPathFromProcess(captureProcessRead(memory), pathPtr)).toEqual({
      value: "a".repeat(4095),
    });

    bytes.fill("b".charCodeAt(0), pathPtr, pathPtr + 4096);
    bytes[pathPtr + 4096] = 0;
    expect(worker.readExecPathFromProcess(captureProcessRead(memory), pathPtr)).toEqual({ errno: 36 });

    bytes[bytes.byteLength - 1] = "c".charCodeAt(0);
    expect(worker.readExecPathFromProcess(captureProcessRead(memory), bytes.byteLength - 1)).toEqual({ errno: 14 });
    expect(worker.readExecPathFromProcess(captureProcessRead(memory), 0)).toEqual({ errno: 14 });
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
    const detach = vi.fn(() => 0);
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
        exports: {
          kernel_ipc_shmdt_for_process: detach,
          ...sysv.exports,
        },
      },
    });

    // The preflight must force a final publication while the old address
    // space is still readable, but must not touch attachment identity: a
    // failed exec has to be able to keep using it.
    expect(worker.prepareAddressSpaceForExec(7)).toBe(0);
    expect(sysv.callsTo("kernel_shared_mapping_sync_process")).toEqual([
      { name: "kernel_shared_mapping_sync_process", args: [7, 1] },
    ]);
    expect(detach).not.toHaveBeenCalled();
    expect(sysv.count(7)).toBe(1);

    // The Rust exec commit already drained the attachment records, so
    // finalization forgets the mirror WITHOUT detaching: repeating the detach
    // would release a different same-segment attachment.
    expect(worker.finalizeAddressSpaceForExec(7)).toBe(0);
    expect(sysv.callsTo("kernel_shared_mapping_release_process")).toEqual([
      { name: "kernel_shared_mapping_release_process", args: [7, 0, 0] },
    ]);
    expect(detach).not.toHaveBeenCalled();
    expect(sysv.count(7)).toBe(0);
  });

  // Epoll registrations need no exec-time pruning here: the kernel owns them
  // and drops those whose description close-on-exec closed.
  it("commits the exact caller and target", () => {
    let ambientPid = 0;
    let committedCaller = 0;
    let committedTarget = 0;
    const openFds = new Set([6, 8]);
    const worker = createWorker({
      processes: pendingExecProcesses(),
      currentHandlePid: 0,
      kernelInstance: {
        exports: {
          kernel_exec_commit: (
            _pid: number,
            tid: number,
            target: number,
          ) => {
            ambientPid = worker.currentHandlePid;
            committedCaller = tid;
            committedTarget = target;
            return 0;
          },
          kernel_fd_is_open: (_pid: number, fd: number) => openFds.has(fd) ? 1 : 0,
        },
      },
    });

    expect(worker.kernelExecCommit(7, 11, 13)).toBe(0);
    expect(committedCaller).toBe(11);
    expect(committedTarget).toBe(13);
    expect(ambientPid).toBe(7);
    expect(worker.currentHandlePid).toBe(0);
  });

  it("fails loudly when the target-aware commit export is absent", () => {
    const missingCommit = createWorker({
      currentHandlePid: 0,
      kernelInstance: {
        exports: {},
      },
    });

    expect(() => missingCommit.kernelExecCommit(7, 11, 13)).toThrow(
      "Kernel missing required kernel_exec_commit export",
    );
  });

  it("remaps a TCP listener mirror to its surviving fd alias", () => {
    let committed = false;
    const close = vi.fn();
    const listener = {
      server: { close },
      pid: 7,
      port: 8080,
      connections: new Set(),
    };
    const worker = createWorker({
      processes: pendingExecProcesses(),
      currentHandlePid: 0,
      kernelInstance: {
        exports: {
          kernel_exec_commit: () => {
            committed = true;
            return 0;
          },
          kernel_fd_is_open: (_pid: number, fd: number) => committed && fd === 2048 ? 1 : 0,
          kernel_get_fd_accept_wake_idx: (_pid: number, fd: number) => {
            if (fd === 2048) return 41;
            return !committed && fd === 4 ? 41 : -1;
          },
          kernel_find_listener_fd_by_accept_wake: (_pid: number, wakeIdx: number) =>
            committed && wakeIdx === 41 ? 2048 : -1,
        },
      },
      tcpListenerTargets: new Map([[8080, [{ pid: 7, fd: 4 }]]]),
      tcpListenerRRIndex: new Map([[8080, 0]]),
      tcpListeners: new Map([["7:4", listener]]),
    });

    expect(worker.kernelExecCommit(7, 7, 13)).toBe(0);
    expect(worker.tcpListenerTargets.get(8080)).toEqual([{ pid: 7, fd: 2048 }]);
    expect(worker.tcpListeners.has("7:4")).toBe(false);
    expect(worker.tcpListeners.get("7:2048")).toEqual(listener);
    expect(close).not.toHaveBeenCalled();
  });

  it("remaps a listener after its original mirrored fd was already closed", () => {
    const listener = {
      server: { close: vi.fn() },
      pid: 7,
      port: 8080,
      connections: new Set(),
    };
    const worker = createWorker({
      processes: pendingExecProcesses(),
      currentHandlePid: 0,
      kernelInstance: {
        exports: {
          kernel_exec_commit: () => 0,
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
      tcpListenerRRIndex: new Map([[8080, 0]]),
      tcpListeners: new Map([["7:4", listener]]),
    });

    expect(worker.kernelExecCommit(7, 7, 13)).toBe(0);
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
  // The kernel's launch decisions: no memory group, the ordinary backend.
  if (!Object.prototype.hasOwnProperty.call(suppliedExports, "kernel_memory_group_launch_target")) {
    exports.kernel_memory_group_launch_target = vi.fn(() => 0n);
  }
  if (!Object.prototype.hasOwnProperty.call(suppliedExports, "kernel_exec_target_backend")) {
    exports.kernel_exec_target_backend = vi.fn(() => 0);
  }

  const kernelMemory = overrides.kernelMemory instanceof WebAssembly.Memory
    ? overrides.kernelMemory
    : new WebAssembly.Memory({ initial: 4, maximum: 8 });
  const spawnTargetBytes = new Uint8Array(resolvedProgram().programBytes);
  if (!("kernel_spawn_exec_target_prepare" in exports)) {
    exports.kernel_spawn_exec_target_prepare = vi.fn(() => 31);
  }
  if (!("kernel_exec_target_size" in exports)) {
    exports.kernel_exec_target_size = vi.fn(() =>
      BigInt(spawnTargetBytes.byteLength)
    );
  }
  if (!("kernel_exec_target_read" in exports)) {
    exports.kernel_exec_target_read = vi.fn((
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
      const count = Math.min(
        capacity,
        spawnTargetBytes.byteLength - offset,
      );
      new Uint8Array(kernelMemory.buffer, destination, count).set(
        spawnTargetBytes.subarray(offset, offset + count),
      );
      return count;
    });
  }
  if (!("kernel_exec_target_cancel" in exports)) {
    exports.kernel_exec_target_cancel = vi.fn(() => 0);
  }
  if (!("kernel_exec_target_admit" in exports)) {
    exports.kernel_exec_target_admit = admitProgram(kernelMemory);
  }
  if (!("kernel_process_metadata_read" in exports)) {
    // No argv or environment entries: index 0 is already past the end.
    exports.kernel_process_metadata_read = vi.fn(() => -22);
  }
  if (!("kernel_spawn_exec_commit" in exports)) {
    exports.kernel_spawn_exec_commit = vi.fn(() => 0);
  }
  if (!("kernel_publish_spawn_child" in exports)) {
    exports.kernel_publish_spawn_child = vi.fn(() => -1);
  }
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
  exports.kernel_handle_channel = vi.fn(
    (offset: number | bigint) => {
      const scratchPointer = workerScratchPointers.get(worker);
      if (scratchPointer === undefined || Number(offset) !== scratchPointer) {
        throw new Error("clone did not use the owned test scratch region");
      }
      const kernelView = new DataView(kernelMemory.buffer, Number(offset));
      kernelView.setBigInt64(CH_RETURN, BigInt(tid), true);
      return 0;
    },
  );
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

function resolvedProgram() {
  const programBytes = Uint8Array.from([
    0x00, 0x61, 0x73, 0x6d,
    0x01, 0x00, 0x00, 0x00,
  ]).buffer;
  return {
    programBytes,
    programModule: new WebAssembly.Module(programBytes),
    argv: [],
  };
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


describe("prepared exec backend ownership", () => {
  function setup(events: string[]) {
    const reservation = Object.freeze({ kind: "memory-group-exec" as const,
      layout: Object.freeze(computeProcessMemoryLayout({ ptrWidth: 4, maxPages: 512, heapBase: 0 })) });
    const rollback = vi.fn<PreparedExecBackend['rollback']>(() => {});
    const committed = vi.fn(() => { events.push("committed"); });
    // The memory-group exec backend admits the grouped worker's extension set,
    // as kernel-worker.ts's real backend does; fixtures built since the stat
    // cache landed require kandelo.stat-cache.v1.
    const prepareBackend = vi.fn(() => ({ reservation, supportedProgramExtensions: GROUPED_WORKER_EXTENSIONS, rollback, committed }));
    const cancel = vi.fn(() => { events.push("target-cancel"); return 0; });
    const options: PreparedExecLaunchOptions = {
      kernel: { execTargetSize: () => BigInt(preparedExecFixture.byteLength),
        execTargetRead: (_pid, _target, offset, output) => {
          const count = Math.min(output.length, preparedExecFixture.length - Number(offset));
          output.set(preparedExecFixture.subarray(Number(offset), Number(offset) + count)); return count;
        }, execTargetAdmit: () => ({ kind: "program" }), execTargetCancel: cancel },
      ownerPid: 7, pid: 7, callerTid: 7, diagnosticPath: "/bin/exact", argv: ["exact"], envp: [], expectedAbi: ABI_VERSION,
      prepareInitialTarget: () => 31, prepareInterpreterTarget: () => { throw Error('not a script'); },
      shareProgramImage,
      compileModule: bytes => WebAssembly.compile(bytes), prepareBackend,
      commitTarget: (_target, _size, consumed) => { consumed(); events.push('commit'); return 0; },
    };
    return { options, reservation, rollback, committed, prepareBackend, cancel };
  }

  it("compiles the observed bytes of the bound image and keeps final admission and commit", async () => {
    const events: string[] = [];
    const { options } = setup(events);
    // An extra empty custom section distinguishes the replacement from the source.
    const image = new Uint8Array([...preparedExecFixture, 0, 1, 0]);
    const execTargetSize = vi.fn(options.kernel.execTargetSize);
    const execTargetAdmit = vi.fn(options.kernel.execTargetAdmit);
    const compileModule = vi.fn(options.compileModule);
    const commitTarget = vi.fn(options.commitTarget);
    const result = await launchPreparedExecTarget({
      ...options,
      kernel: { ...options.kernel, execTargetSize, execTargetAdmit },
      prepareImage: async () => image,
      shareProgramImage,
      compileModule,
      commitTarget,
    }, async request => {
      expect(new Uint8Array(request.targetBytes)).toEqual(image);
      return { startAfterCommit: async () => 0, onCommitFailure: () => {} };
    });
    expect(result).toBe(0);
    expect(execTargetSize).toHaveBeenCalledOnce();
    expect(execTargetAdmit).toHaveBeenCalledTimes(2);
    // This kernel double attests no content identity for the bound image.
    expect(compileModule).toHaveBeenCalledExactlyOnceWith(image.buffer, undefined);
    expect(commitTarget).toHaveBeenCalledExactlyOnceWith(31, image.byteLength, expect.any(Function));
  });

  it('joins physical rollback before returning precommit allocation refusal or cancelling the target', async () => {
    const events: string[] = [], h = setup(events);
    let enter!: () => void, finish!: () => void;
    const entered = new Promise<void>(resolve => { enter = resolve; });
    const finished = new Promise<void>(resolve => { finish = resolve; });
    h.rollback.mockImplementation(async outcome => { events.push(outcome); enter(); await finished; events.push('physical-released'); });
    const launch = launchPreparedExecTarget(h.options, async request => {
      expect(request.groupedExec).toBe(h.reservation);
      expect(request).not.toHaveProperty('target'); expect(request).not.toHaveProperty('commit');
      return -12;
    });
    await entered;
    expect(events).toEqual(['uncommitted']); expect(h.cancel).not.toHaveBeenCalled();
    finish(); await expect(launch).resolves.toBe(-12);
    expect(events).toEqual(['uncommitted', 'physical-released', 'target-cancel']);
    expect(h.rollback).toHaveBeenCalledOnce(); expect(h.committed).not.toHaveBeenCalled();
  });

  it('joins both backend rollback and async failure hook for a rejected commit', async () => {
    const events: string[] = [], h = setup(events);
    h.options = { ...h.options, commitTarget: (_target, _size, consumed) => { consumed(); return -11; } };
    h.rollback.mockImplementation(async outcome => { await Promise.resolve(); events.push(outcome); });
    const start = vi.fn(async () => 0);
    await expect(launchPreparedExecTarget(h.options, async () => ({ startAfterCommit: start,
      onCommitFailure: async code => { expect(code).toBe(-11); await Promise.resolve(); events.push('failure-hook'); },
    }))).resolves.toBe(-11);
    expect(events).toEqual(['rejected', 'failure-hook']); expect(start).not.toHaveBeenCalled(); expect(h.cancel).not.toHaveBeenCalled();
  });

  it('labels consumed-token exceptions uncertain and never repeats target cancellation', async () => {
    const events: string[] = [], h = setup(events), failure = Error('host import failed after consume');
    h.options = { ...h.options, commitTarget: (_target, _size, consumed) => { consumed(); throw failure; } };
    await expect(launchPreparedExecTarget(h.options, async () => ({ onCommitFailure: async () => { events.push('failure-hook'); },
      startAfterCommit: async () => { throw Error('must not start'); } }))).rejects.toBe(failure);
    expect(h.rollback).toHaveBeenCalledExactlyOnceWith('uncertain'); expect(h.cancel).not.toHaveBeenCalled();
  });

  it('publishes backend ownership and starts on the same commit stack before queued callbacks', async () => {
    const events: string[] = [], h = setup(events);
    h.options = { ...h.options, commitTarget: (_target, _size, consumed) => {
      consumed(); events.push('commit'); queueMicrotask(() => events.push('microtask')); return 0;
    } };
    await expect(launchPreparedExecTarget(h.options, async () => ({ onCommitFailure: () => { throw Error('not rejected'); },
      startAfterCommit: async () => { events.push('start'); return 0; } }))).resolves.toBe(0);
    expect(events).toEqual(['commit', 'committed', 'start', 'microtask']); expect(h.rollback).not.toHaveBeenCalled();
  });

  it('rolls back prepared storage after compilation failure before cancelling the retained target', async () => {
    const events: string[] = [], h = setup(events);
    h.options = { ...h.options, compileModule: async () => { throw new WebAssembly.CompileError('bad module'); } };
    h.rollback.mockImplementation(async outcome => { events.push(outcome); });
    const callback = vi.fn(async () => -1);
    await expect(launchPreparedExecTarget(h.options, callback)).rejects.toMatchObject({ errno: 8 });
    expect(events).toEqual(['uncommitted', 'target-cancel']); expect(callback).not.toHaveBeenCalled();
  });
});
