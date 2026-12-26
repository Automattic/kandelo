import { vi } from "vitest";
import { ABI_VERSION, PROCESS_FORK_MODE_FORK, PROCESS_FORK_MODE_VFORK } from "../../src/generated/abi";
import type { CentralizedKernelWorker, ForkLaunchRequest } from "../../src/kernel-worker";
import type { PreparedExecLaunchRequest } from "../../src/exec-target";
import { ForkExternrefProcessOwner } from "../../src/fork-externref-process-owner";
import type { ProcessLayout } from "../../src/process-layout";
import type { LaunchedImage } from "../../src/program-launcher";
import { ProgramRuntime, type ProgramMessage } from "../../src/program-runtime";
import { SharedLibraries } from "../../src/shared-libraries";
import { threadSlotAt } from "../../src/thread-slots";
import { WasmModuleCache } from "../../src/wasm-module-cache";
import { MockWorkerHandle, type WorkerHandle } from "../../src/worker-adapter";
import type { CentralizedWorkerInitMessage } from "../../src/worker-protocol";
import { grantedMemories } from "./granted-memories";
import { decidingKernel } from "./program-driver-fixture";
import { kernelSyscallSubmitModules } from "./syscall-submit-module";

const PAGE = 65536;
export const PARENT = 41, CHILD = 73;
const CHANNEL = 2 * PAGE;
const programBytes = new Uint8Array(new SharedArrayBuffer(8));
programBytes.set([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]);
const programModule = new WebAssembly.Module(programBytes.slice());
const syscallSubmit = await kernelSyscallSubmitModules();

/** Whether the kernel lets a prepared Worker run. */
export type StartAnswer = "started" | "dead" | "stale" | "deferred";

/**
 * The real program runtime with a kernel that decides about memory and about
 * how programs end as the real one does. It runs no guest: whether a process
 * lives and may start is the test's to say, and every call is written down.
 */
export async function programRuntimeFixture({ ptrWidth = 4, worker, terminationProvesQuiescence = true }: {
  ptrWidth?: 4 | 8;
  worker?: () => WorkerHandle;
  terminationProvesQuiescence?: boolean;
} = {}) {
  const layout: ProcessLayout = { ptrWidth, channelOffset: CHANNEL, initialPages: 4, maximumPages: 4 };
  const { memories, facts } = grantedMemories();
  const log: string[] = [];
  const messages: ProgramMessage[] = [];
  const exits: [number, number][] = [];
  const workers: { init: CentralizedWorkerInitMessage; handle: WorkerHandle }[] = [];
  /** What the kernel answers. */
  const answers = { start: "started" as StartAnswer, lives: true, exitSignal: 0, handoff: false };
  const note = <T>(line: string, value: T): T => { log.push(line); return value; };
  let run!: () => void, cancel!: () => void;
  let startAsked = Promise.withResolvers<void>();
  const kernel = Object.assign(await decidingKernel(), {
    deactivateProcess: (pid: number, expected?: WebAssembly.Memory) =>
      !runtime.images.has(pid) || runtime.images.get(pid)!.memory === expected,
    processLimits: { maximumPages: 4, threads: 0 },
    wasmModules: new WasmModuleCache(),
    // No program in the fixture loads a library.
    sharedLibraries: new SharedLibraries({
      version: async () => 0, read: async () => null, admitTranslation: async () => undefined,
    }),
    shouldLaunchPendingChild: (pid) => note(`lives? ${pid}`, answers.lives),
    isProcessExecutionActive: (pid) => note(`active? ${pid}`, answers.lives),
    isExecHandoffActive: () => answers.handoff,
    registerProcess: (pid) => note(`register ${pid}`, undefined),
    inheritProcessSharedMappings: (_parent, child) => note(`inherit ${child}`, undefined),
    prepareAddressSpaceForExec: (pid) => note(`publish ${pid}`, 0),
    takeCommittedExecTransition: (pid) => note(`transition ${pid}`, {
      secureExec: false, retiredChannelOffsets: new Set([CHANNEL]), addressSpaceResult: 0,
    }),
    prepareProcessForExec: (pid) => note(`retire ${pid}`, true),
    finalizeExecHandoffTermination: () => answers.exitSignal || -1,
    finishProcessExecHandoff: (pid) => note(`handed over ${pid}`, undefined),
    finalizePendingChildTermination: () => answers.exitSignal,
    takeCommittedExecSecureExec: () => false,
    takeVforkSlot: () => note("vfork slot", { id: 1, ...threadSlotAt(0, 4 * PAGE, { offset: 0, byteLength: PAGE }) }),
    giveBackThreadSlot: (_pid, id) => note(`slot ${id} back`, undefined),
    reserveHostRegionAt: (_pid, address) => address,
    processSecureExec: () => false,
    getKernelAbiVersion: () => ABI_VERSION,
    getKernelAbiContractDigest: () => null,
    syscallSubmitModules: () => syscallSubmit,
    forkResumeStatus: () => new SharedArrayBuffer(4),
    forkResumeModules: () => undefined,
    retirementChecksModule: () => undefined,
    programArtifactPolicy: () => undefined,
    getWorkerRealtimeClock: () => undefined,
    createStatLeaseBinding: () => undefined,
    // Direct syscalls are off in these launches.
    directAttachment: () => undefined,
    startProcessWorkerWhenRunnable(pid, _memory, start, stop, failed) {
      log.push(`start? ${pid}`);
      run = start;
      cancel = stop;
      startAsked.resolve();
      if (answers.start === "dead" || answers.start === "stale") stop();
      else if (answers.start === "started") {
        try { start(); } catch (error) {
          stop();
          if (!failed?.(error)) log.push(`kernel ends ${pid}`);
        }
      }
      return answers.start;
    },
  } satisfies Partial<CentralizedKernelWorker>);
  const runtime: ProgramRuntime = new ProgramRuntime({
    kernel: () => kernel as unknown as CentralizedKernelWorker,
    memories: () => memories,
    grouped: () => undefined,
    createWorker(init) {
      log.push("worker");
      // A real adapter copies the message.
      const handle = worker?.() ?? new MockWorkerHandle();
      workers.push({ init: { ...(init as CentralizedWorkerInitMessage) }, handle });
      return handle;
    },
    post: (message) => { messages.push(message); },
    publishExit: (pid, _image, status) => { exits.push([pid, status]); },
    imageFields: () => ({}),
    terminationProvesQuiescence,
    tracing: () => false,
    wantsTestFault: () => false,
    fatal: (error) => { throw error; },
  });
  const callbacks = runtime.callbacks();
  const spawnProgram = { programBytes: programBytes.buffer as SharedArrayBuffer, programModule, argv: ["child"], layout };
  /** A running parent, started as a child of nobody. */
  await callbacks.onSpawn!(1, PARENT, spawnProgram, []);
  const parent = runtime.images.get(PARENT)!;
  // No guest forked, so the parent's memory has no graph to copy.
  const forkExternrefs = vi.spyOn(ForkExternrefProcessOwner.prototype, "forkGenerationFromContinuation")
    .mockImplementation(function (this: ForkExternrefProcessOwner, _parent, childPid) {
      return { generation: this.startGeneration(childPid) } as ReturnType<ForkExternrefProcessOwner["forkGenerationFromContinuation"]>;
    });
  log.length = messages.length = workers.length = 0;
  startAsked = Promise.withResolvers<void>();
  const forkRequest = (mode: number): ForkLaunchRequest => ({
    parentPid: PARENT, childPid: CHILD, mode: mode as ForkLaunchRequest["mode"], parentMemory: parent.memory,
    continuation: { kind: "main", forkBufAddr: 3 * PAGE + 32 },
    ...(mode === PROCESS_FORK_MODE_VFORK ? { borrowedReplay: { prefixBytes: 32, scratchBytes: 0 } } : {}),
  });
  return {
    runtime, kernel, memories, facts, answers, log, messages, exits, workers, callbacks, parent, forkExternrefs,
    get child(): LaunchedImage | undefined { return runtime.images.get(CHILD); },
    /** The last Worker as a mock. */
    get mock(): MockWorkerHandle { return workers.at(-1)!.handle as MockWorkerHandle; },
    /** Resolves when a launch asks the kernel to run its Worker. */
    get startAsked() { return startAsked.promise; },
    run: () => run(),
    cancel: () => cancel(),
    spawn: () => callbacks.onSpawn!(PARENT, CHILD, spawnProgram, []),
    fork: () => callbacks.onFork!(forkRequest(PROCESS_FORK_MODE_FORK)),
    vfork: () => callbacks.onFork!(forkRequest(PROCESS_FORK_MODE_VFORK)),
    exec: (pid = PARENT) => callbacks.onExec!({
      pid, diagnosticPath: "/bin/next", argv: ["next"], envp: [], layout,
      targetBytes: spawnProgram.programBytes, targetModule: programModule,
    } satisfies PreparedExecLaunchRequest),
    /** The Worker said that it no longer uses its memory. */
    quiesce(image: LaunchedImage) { image.workerQuiescence.settle(); image.execRetirement.settle(); },
  };
}
