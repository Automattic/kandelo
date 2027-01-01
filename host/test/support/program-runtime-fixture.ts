import { vi } from "vitest";
import { PROCESS_FORK_MODE_FORK, PROCESS_FORK_MODE_VFORK, PROGRAM_CONTROL, WORKER_LEFT } from "../../src/generated/abi";
import type { KernelDriver } from "../../src/kernel/driver";
import type { DirectWorkers } from "../../src/direct/direct-workers";
import type { OwnerRequests } from "../../src/kernel/owner-requests";
import type { PreparedProgram } from "../../src/kernel/exec-target";
import type { ProcessLayout } from "../../src/kernel/process-layout";
import type { LaunchedImage } from "../../src/kernel/program-launcher";
import { PreparedExecTargetError } from "../../src/kernel/exec-target";
import { decodeProgramRecords, type ProgramRecord } from "../../src/kernel/program-records";
import { ProgramRuntime, type ProgramMessage } from "../../src/kernel/program-runtime";
import { SharedLibraries } from "../../src/kernel/shared-libraries";
import { WasmModuleCache } from "../../src/kernel/wasm-module-cache";
import { MockWorkerHandle, type WorkerHandle } from "../../src/shared/worker-adapter";
import type { CentralizedWorkerInitMessage } from "../../src/program/worker-protocol";
import { grantedMemories } from "./granted-memories";
import { decidingKernel } from "./program-driver-fixture";
import { bindPlainProgramFacts } from "./program-facts";
import { kernelSyscallSubmitModules } from "./syscall-submit-module";

const PAGE = 65536;
export const PARENT = 41, CHILD = 73, FIRST = 90;
const ESRCH = 3;
const CHANNEL = 2 * PAGE;
const programBytes = new Uint8Array(new SharedArrayBuffer(8));
programBytes.set([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]);
const programModule = bindPlainProgramFacts(new WebAssembly.Module(programBytes.slice()));
const syscallSubmit = await kernelSyscallSubmitModules();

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
  /** The process and the number of each program that got its memory, and of each
   * that ended. */
  const registered: [pid: number, program: number][] = [], ended: [pid: number, program: number][] = [];
  /** What the kernel answers. */
  const answers = { lives: true, ended: undefined as number | undefined, reaped: false, handoff: false, commit: 0 };
  const note = <T>(line: string, value: T): T => { log.push(line); return value; };
  let startAsked = Promise.withResolvers<void>();
  const program: PreparedProgram = {
    diagnosticPath: "/bin/child", layout,
    targetBytes: programBytes.buffer as SharedArrayBuffer, targetModule: programModule,
  };
  const { effects: EFFECT, facts: FACT, drops: DROP, reasons: REASON, kernel_programs } = PROGRAM_CONTROL;
  /** Of the forks and vforks, by launch. */
  const forks = new Map<number, { mode: number; over(result: number | "contained"): void }>();
  /** What the kernel says next about the programs it launches. */
  const launchEffects: ProgramRecord[] = [];
  const tell = (kind: number, record: Partial<ProgramRecord>): void => {
    launchEffects.push({ kind, program: 0, task: 0, a: 0, b: 0, c: 0, ...record });
  };
  const launches = new Map<number, { pid: number; stays: boolean; exec: boolean; prepared(errno: number): void }>();
  /** Execs that wait for the program they replace, by launch, with what that
   * one still has once the host has named it. */
  const replacing = new Map<number, { task: number; old?: number; workers: Set<number> }>();
  /** The part of the kernel's rule that a launch without a real kernel needs. */
  const advanceReplacing = (): void => {
    for (const [program, { task, old, workers }] of replacing) {
      const ended = !answers.lives || answers.reaped || answers.ended !== undefined;
      if (!ended && (old === undefined || workers.size > 0)) continue;
      replacing.delete(program);
      if (ended) tell(EFFECT.drop, { program, task, a: DROP.ended });
      else tell(EFFECT.start, { program, task, c: 1 });
    }
  };
  let nextLaunch = kernel_programs;
  const deciding = await decidingKernel();
  const kernel = Object.assign(deciding, {
    programReport: ((report) => (facts, perform) => {
      for (const { kind, program, task: about, a } of decodeProgramRecords(facts)) {
        if (kind === FACT.ended) ended.push([about, program]);
        for (const exec of replacing.values()) {
          if (kind === FACT.ended && a === REASON.replaced && about === exec.task) exec.old = program;
          if (program !== exec.old) continue;
          if (kind === FACT.worker) exec.workers.add(about);
          if (kind === FACT.workerGone) exec.workers.delete(about);
        }
        const fork = forks.get(program);
        if (fork !== undefined && (kind === FACT.prepared || kind === FACT.returned)) {
          const task = CHILD;
          if (kind === FACT.returned) {
            note(a === 1 ? "memory back" : "memory in doubt", undefined);
            if (a === 0) tell(EFFECT.contain, { program, task, a: PARENT });
            fork.over(a === 1 ? 0 : "contained");
          } else if (a !== 0) tell(EFFECT.drop, { program, task, a: DROP.removed, b: a });
          else if ((!answers.lives || answers.reaped || answers.ended !== undefined) && fork.mode === PROCESS_FORK_MODE_FORK) tell(EFFECT.drop, { program, task, a: DROP.ended });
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
        else if (launch.exec) {
          tell(EFFECT.replace, { program, task });
          note(`commit ${task}`, undefined);
          replacing.set(program, { task, workers: new Set() });
        } else tell(EFFECT.start, { program, task });
        launch.prepared(errno);
      }
      advanceReplacing();
      report(facts, (effects) => perform([...launchEffects.splice(0), ...effects]));
    })(deciding.programReport) as KernelDriver["programReport"],
    prepareProgram: async () => program,
    processCouldNotStart: (pid) => note(`kernel ends ${pid}`, undefined),
    deactivateProcess: (pid: number, expected?: WebAssembly.Memory) =>
      !runtime.images.has(pid) || runtime.images.get(pid)!.memory === expected,
    processLimits: { maximumPages: 4, threads: 0 },
    wasmModules: new WasmModuleCache(),
    // No program in the fixture loads a library.
    sharedLibraries: new SharedLibraries({
      version: async () => 0, read: async () => null, admitTranslation: async () => undefined,
    }, () => { throw new Error("no library is read here"); }),
    isExecHandoffActive: () => answers.handoff,
    registerProcess(program, pid) {
      registered.push([pid, program]);
      // The launch goes on in the same turn.
      setTimeout(startAsked.resolve);
      return note(`register ${pid}`, answers.lives && !answers.reaped && answers.ended === undefined ? { runs: true } : { ended: true });
    },
    replacedMainWasTold: (pid) => note(`replaced ${pid}`, true),
    programState: (pid) => note(`state of ${pid}`, answers.ended ?? (answers.lives && !answers.reaped ? "runs" : "gone")),
    forkLaunch: (program) => ({
      continuation: 3 * PAGE + 32,
      ...(forks.get(program)!.mode === PROCESS_FORK_MODE_VFORK
        ? { slot: { address: 0, prefixBytes: 32, scratchBytes: 0 } } : {}),
    }),
    syscallSubmitModules: () => syscallSubmit,
    wasiModule: () => undefined,
    forkResumeStatus: () => new SharedArrayBuffer(4),
    forkResumeModules: () => undefined,
    retirementChecksModule: () => undefined,
    // The rule is the kernel's (runtime_core::worker_left).
    workerLeft: () => answers.lives && answers.ended === undefined ? WORKER_LEFT.failed : WORKER_LEFT.expected,
    getWorkerRealtimeClock: () => undefined,
    createStatLeaseBinding: () => undefined,
    // Direct syscalls are off in these launches.
    direct: { attachment: () => undefined, failIfHeldLock: () => false, release() {} } as unknown as DirectWorkers,
  } satisfies Partial<KernelDriver>);
  const runtime: ProgramRuntime = new ProgramRuntime({
    kernel: () => kernel as unknown as KernelDriver,
    memories: () => memories,
    hasMemoryGroups: () => false,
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
    runtime, kernel, memories, facts, answers, registered, ended, log, messages, exits, workers, callbacks, parent,
    get child(): LaunchedImage | undefined { return runtime.images.get(CHILD); },
    /** The last Worker as a mock. */
    get mock(): MockWorkerHandle { return workers.at(-1)!.handle as MockWorkerHandle; },
    /** Resolves when a launch has asked whether its Worker may run, and has
     * acted on the answer. */
    get startAsked() { return startAsked.promise; },
    spawn: () => launch(CHILD, PARENT),
    fork: () => fork(PROCESS_FORK_MODE_FORK),
    vfork: () => fork(PROCESS_FORK_MODE_VFORK),
    exec: (pid = PARENT) => launch(pid),
    /** Have the computer's file /bin/first launched for the embedder. The
     * kernel starts it, or refuses it with `errno` for `reason`. */
    async first(errno = 0, reason = "", stage: "find" | "commit" = "find"): Promise<Extract<ProgramMessage, { type: "response" }>> {
      const program = nextLaunch++;
      Object.assign(kernel, {
        requests: {
          async runProgram(_path, _image, _body, made) {
            made(note("create", FIRST));
            const refused = errno !== 0;
            const answered = new Promise<void>((resolve, reject) => {
              launches.set(program, { pid: FIRST, exec: false, stays: true, prepared(failed) {
                launches.delete(program);
                if (failed === 0) resolve(); else reject(refusal(failed));
              } });
            });
            const refusal = (failed: number) => {
              note(`refuse ${FIRST}`, undefined);
              return reason === ""
                ? new PreparedExecTargetError("the kernel could not start the program", failed, false)
                : new PreparedExecTargetError(`the program is not runnable: ${reason}`, failed);
            };
            answers.commit = stage === "commit" ? errno : 0;
            if (stage === "find" && refused) throw refusal(errno);
            tell(EFFECT.prepare, { program, task: FIRST });
            callbacks.onLaunch!();
            return answered;
          },
        } as Partial<OwnerRequests> as OwnerRequests,
        removeProcessFromKernelTable: (pid) => note(`remove ${pid}`, undefined),
      } satisfies Partial<KernelDriver>);
      await runtime.spawn({
        type: "run_program", requestId: 9, program: "/bin/first", terminal: false, order: new Uint8Array(),
      });
      return messages.find((message) => message.type === "response")!;
    },
    /** The Worker said that it no longer uses its memory. */
    quiesce(image: LaunchedImage) { image.workerQuiescence.settle(); },
  };
}
