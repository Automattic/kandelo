import { vi } from "vitest";
import { ABI_VERSION, PROCESS_FORK_MODE_FORK, PROCESS_FORK_MODE_VFORK, PROGRAM_CONTROL } from "../../src/generated/abi";
import type { CentralizedKernelWorker } from "../../src/kernel-worker";
import type { PreparedProgram } from "../../src/exec-target";
import { ForkExternrefProcessOwner } from "../../src/fork-externref-process-owner";
import type { ProcessLayout } from "../../src/process-layout";
import type { LaunchedImage } from "../../src/program-launcher";
import { decodeProgramRecords, type ProgramRecord } from "../../src/program-records";
import { ProgramRuntime, type ProgramMessage } from "../../src/program-runtime";
import { SharedLibraries } from "../../src/shared-libraries";
import { WasmModuleCache } from "../../src/wasm-module-cache";
import { MockWorkerHandle, type WorkerHandle } from "../../src/worker-adapter";
import type { CentralizedWorkerInitMessage } from "../../src/worker-protocol";
import { grantedMemories } from "./granted-memories";
import { decidingKernel } from "./program-driver-fixture";
import { kernelSyscallSubmitModules } from "./syscall-submit-module";

const PAGE = 65536;
export const PARENT = 41, CHILD = 73, FIRST = 90;
const ESRCH = 3;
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
  const answers = { start: "started" as StartAnswer, lives: true, exitSignal: 0, handoff: false, commit: 0 };
  const note = <T>(line: string, value: T): T => { log.push(line); return value; };
  let run!: () => void, cancel!: () => void;
  let startAsked = Promise.withResolvers<void>();
  const program: PreparedProgram = {
    diagnosticPath: "/bin/child", argv: ["child"], envp: [], layout,
    targetBytes: programBytes.buffer as SharedArrayBuffer, targetModule: programModule,
  };
  const { effects: EFFECT, facts: FACT, drops: DROP, kernel_programs } = PROGRAM_CONTROL;
  /** Of the forks and vforks, by launch. */
  const forks = new Map<number, { mode: number; over(result: number | "contained"): void }>();
  /** What the kernel says next about the programs it launches. */
  const launchEffects: ProgramRecord[] = [];
  const tell = (kind: number, record: Partial<ProgramRecord>): void => {
    launchEffects.push({ kind, program: 0, task: 0, a: 0, b: 0, c: 0, ...record });
  };
  const launches = new Map<number, { pid: number; stays: boolean; exec: boolean; prepared(errno: number): void }>();
  let nextLaunch = kernel_programs;
  const deciding = await decidingKernel();
  const kernel = Object.assign(deciding, {
    programReport: ((report) => (facts, perform) => {
      for (const { kind, program, a } of decodeProgramRecords(facts)) {
        const fork = forks.get(program);
        if (fork !== undefined) {
          const task = CHILD;
          if (kind === FACT.returned) {
            note(a === 1 ? "memory back" : "memory in doubt", undefined);
            if (a === 0) tell(EFFECT.contain, { program, task, a: PARENT });
            fork.over(a === 1 ? 0 : "contained");
          } else if (a !== 0) tell(EFFECT.drop, { program, task, a: DROP.removed, b: a });
          else if (!answers.lives && fork.mode === PROCESS_FORK_MODE_FORK) tell(EFFECT.drop, { program, task, a: DROP.ended });
          else tell(EFFECT.start, { program, task });
          if (kind === FACT.prepared && (a !== 0 || fork.mode === PROCESS_FORK_MODE_FORK)) fork.over(a);
          continue;
        }
        const launch = launches.get(program);
        if (launch === undefined || kind !== FACT.prepared) continue;
        const task = launch.pid;
        const errno = a || (launch.stays && answers.commit) || (launch.stays && !answers.lives ? ESRCH : 0);
        if (errno !== 0) tell(EFFECT.drop, { program, task, a: launch.stays ? DROP.stays : DROP.removed, b: errno });
        else if (!answers.lives) tell(EFFECT.drop, { program, task, a: DROP.ended });
        else {
          tell(EFFECT.start, { program, task, c: launch.exec ? 1 : 0 });
          if (launch.exec) note(`commit ${task}`, undefined);
        }
        launch.prepared(errno);
      }
      report(facts, (effects) => perform([...launchEffects.splice(0), ...effects]));
    })(deciding.programReport) as CentralizedKernelWorker["programReport"],
    prepareProgram: async () => program,
    processCouldNotStart: (pid) => note(`kernel ends ${pid}`, undefined),
    deactivateProcess: (pid: number, expected?: WebAssembly.Memory) =>
      !runtime.images.has(pid) || runtime.images.get(pid)!.memory === expected,
    processLimits: { maximumPages: 4, threads: 0 },
    wasmModules: new WasmModuleCache(),
    // No program in the fixture loads a library.
    sharedLibraries: new SharedLibraries({
      version: async () => 0, read: async () => null, admitTranslation: async () => undefined,
    }),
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
    forkLaunch: (program) => ({
      continuation: 3 * PAGE + 32,
      ...(forks.get(program)!.mode === PROCESS_FORK_MODE_VFORK
        ? { slot: { address: 0, prefixBytes: 32, scratchBytes: 0 } } : {}),
    }),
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
  /** Launch a program as the kernel does: in new process `pid`, a child of
   * `parentPid`, or in the place of what `pid` runs. Resolves once the host is
   * done with it, to the errno of a launch that failed. */
  const launch = async (pid: number, parentPid?: number): Promise<number> => {
    const id = nextLaunch++;
    const exec = parentPid === undefined;
    const { creators } = runtime;
    const done = Promise.withResolvers<void>();
    const acquire = creators.acquire.bind(creators);
    creators.acquire = (operation) => {
      const { release } = acquire(operation);
      return { release: () => { release(); done.resolve(); } };
    };
    try {
      const prepared = Promise.withResolvers<number>();
      launches.set(id, { pid, exec, stays: exec, prepared: prepared.resolve });
      if (!exec) tell(EFFECT.child, { program: id, task: pid, a: parentPid });
      tell(EFFECT.prepare, { program: id, task: pid });
      callbacks.onLaunch!();
      const errno = await prepared.promise;
      // One that was not let in has nothing to give back.
      await (errno === 0 ? done.promise : new Promise((resolve) => setTimeout(resolve, 5)));
      return errno;
    } finally {
      launches.delete(id);
      creators.acquire = acquire;
    }
  };
  /** A running parent, started as a child of nobody. */
  await launch(PARENT, 1);
  const parent = runtime.images.get(PARENT)!;
  // No guest forked, so the parent's memory has no graph to copy.
  const forkExternrefs = vi.spyOn(ForkExternrefProcessOwner.prototype, "forkGenerationFromContinuation")
    .mockImplementation(function (this: ForkExternrefProcessOwner, _parent, childPid) {
      return { generation: this.startGeneration(childPid) } as ReturnType<ForkExternrefProcessOwner["forkGenerationFromContinuation"]>;
    });
  log.length = messages.length = workers.length = 0;
  startAsked = Promise.withResolvers<void>();
  /** Fork the parent as the kernel does. Resolves when the kernel answers it:
   * to the errno, or for a vfork whose memory nobody can vouch for to
   * "contained". */
  const fork = async (mode: number): Promise<number | "contained"> => {
    const program = nextLaunch++;
    const { promise, resolve } = Promise.withResolvers<number | "contained">();
    forks.set(program, { mode, over: resolve });
    tell(EFFECT.child, { program, task: CHILD, a: PARENT });
    tell(EFFECT.fork, { program, task: CHILD, a: mode });
    callbacks.onLaunch!();
    const result = await promise;
    // What the host does with the answer.
    await new Promise((settled) => setTimeout(settled, 5));
    return result;
  };
  return {
    runtime, kernel, memories, facts, answers, log, messages, exits, workers, callbacks, parent, forkExternrefs,
    get child(): LaunchedImage | undefined { return runtime.images.get(CHILD); },
    /** The last Worker as a mock. */
    get mock(): MockWorkerHandle { return workers.at(-1)!.handle as MockWorkerHandle; },
    /** Resolves when a launch asks the kernel to run its Worker. */
    get startAsked() { return startAsked.promise; },
    run: () => run(),
    cancel: () => cancel(),
    spawn: () => launch(CHILD, PARENT),
    fork: () => fork(PROCESS_FORK_MODE_FORK),
    vfork: () => fork(PROCESS_FORK_MODE_VFORK),
    exec: (pid = PARENT) => launch(pid),
    /** Have the machine's file /bin/first launched for the embedder. The
     * kernel starts it, or refuses it with `errno` for `reason`. */
    async first(errno = 0, reason = "", stage: "find" | "commit" = "find"): Promise<Extract<ProgramMessage, { type: "response" }>> {
      const program = nextLaunch++;
      Object.assign(kernel, {
        createProcess: () => note("create", FIRST),
        setCredentials: () => {},
        installHostStdinPipe: () => {},
        removeProcessFromKernelTable: (pid) => note(`remove ${pid}`, undefined),
        execRequestRefusal: () => reason,
        launchFirst(pid) {
          launches.set(program, { pid, exec: false, stays: true, prepared() { launches.delete(program); } });
          answers.commit = stage === "commit" ? errno : 0;
          if (stage === "find" && errno !== 0) tell(EFFECT.drop, { program, task: pid, a: DROP.stays, b: errno });
          else tell(EFFECT.prepare, { program, task: pid });
          return 5;
        },
      } satisfies Partial<CentralizedKernelWorker>);
      await runtime.spawn({ requestId: 9, programPath: "/bin/first", argv: ["first"] }, []);
      return messages.find((message) => message.type === "response")!;
    },
    /** The Worker said that it no longer uses its memory. */
    quiesce(image: LaunchedImage) { image.workerQuiescence.settle(); image.execRetirement.settle(); },
  };
}
