import { threadSlotAt } from "../src/thread-slots";
import { WasmModuleCache } from "../src/wasm-module-cache";
import { SharedLibraries } from "../src/shared-libraries";
import { expect, it, vi } from "vitest";
import { Worker } from "node:worker_threads";
import { once } from "node:events";
import {
  isProcessWorkerStartupCanceled,
} from "../src/worker-quiescence";
import { ProcessGenerationObservations, type ProcessGenerationEventData } from "../src/process-generation-observation";
import type { WorkerHandle } from "../src/worker-adapter";
import { grantedMemories } from "./support/granted-memories";
import type { HostDiagnostic } from "../src/host-diagnostic";
import { ProgramDriver } from "../src/program-driver";
import { ThreadWorkers, type ThreadWorker } from "../src/thread-workers";
import type {
  CentralizedKernelWorker,
  ThreadChannelAttachment,
} from "../src/kernel-worker";
import { MockWorkerAdapter } from "../src/worker-adapter";
import {
  ABI_VERSION,
} from "../src/generated/abi";
import { decidingKernel } from "./support/program-driver-fixture";
import { kernelSyscallSubmitModules } from "./support/syscall-submit-module";

const syscallSubmit = await kernelSyscallSubmitModules();
const forkResumeStatus = new SharedArrayBuffer(4);
/** The channel of a thread whose slot starts at address 0. */
const CHANNEL = 2 * 65536;

/** The real launcher, driver and kernel decisions with a doubled platform.
 * Only a Node Worker that the engine ended is known to have stopped. */
async function actualCloneRetirementControl(
  host: "node" | "browser", ptrWidth: 4 | 8,
  disposition: "stale" | "dead" | "constructor-failure" | "started",
  factory?: () => WorkerHandle,
  /** When another thread's exec replaces the program. */
  execDuring?: "clone" | "clone attachment",
  /** Whether the program cannot go on when a thread of it may still run. */
  needsProof = false,
) {
  let replaced = false;
  const exec = (step: typeof execDuring) => { replaced ||= step === execDuring; };
  const pid = 41, tid = 73;
  const { memories, facts } = grantedMemories();
  const memoryLease = await memories.fresh({ ptrWidth, initialPages: 4, maximumPages: 4 });
  const memory = memoryLease.memory;
  // The kernel handed out slot 1 with the clone.
  const slots = new Set([1]), events: ProcessGenerationEventData[] = [];
  // The mocked Worker never executes the module. Clone admission still
  // compiles a real Wasm module through the same cache as the host entry.
  const programBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0]).buffer;
  const programModule = new WebAssembly.Module(programBytes);
  // What the kernel read when it checked these bytes for the main Worker.
  const functionImports = [{ module: "env", name: "read", importOrdinal: 0, functionIndex: 0, signature: { params: [], results: [] } }];
  const programArtifactPolicy = vi.fn(() => ({ failures: [], functionImports, abiMarkerMissing: false }));
  const info = { memory, memoryLease, programBytes, programModule, ptrWidth, channelOffset: 0,
    libraries: [], secureExec: false,
  };
  const processes = new Map<number, any>([[pid, info]]);
  const observations = new ProcessGenerationObservations(event => events.push(event));
  observations.enable(); observations.admit(pid, info);
  const createWorker = vi.fn((_init: unknown): any => factory?.() ?? new MockWorkerAdapter().createWorker({}));
  const settleRetiredChannelListeners = vi.fn(async () => {});
  let observeLaunch!: () => void;
  const launched = new Promise<void>(resolve => { observeLaunch = resolve; });
  let admitted!: ThreadWorker;
  const originalAdmission = observations.threadAdmitted.bind(observations);
  observations.threadAdmitted = (generation, thread) => {
    admitted = thread as ThreadWorker; originalAdmission(generation, thread);
  };
  const attachThreadChannel = vi.fn(), finalizeThreadExit = vi.fn();
  const kernelWorker = Object.assign(await decidingKernel(), {
    wasmModules: new WasmModuleCache(),
    // No program in the fixture loads a library.
    sharedLibraries: new SharedLibraries({
      version: async () => 0, read: async () => null, admitTranslation: async () => undefined,
    }),
    isExecHandoffActive: () => replaced,
    isProcessExecutionActive: () => { exec("clone attachment"); return execDuring !== "clone"; },
    attachThreadChannel,
    async giveBackThreadSlot(_pid, id, surely) {
      if (surely) expect(slots.delete(id)).toBe(true);
      return surely || !needsProof;
    },
    getKernelAbiVersion: () => ABI_VERSION,
    getKernelAbiContractDigest: () => null,
    syscallSubmitModules: () => syscallSubmit,
    forkResumeStatus: () => forkResumeStatus,
    // Only a JavaScriptCore host has a rewriter.
    retirementChecksModule: () => undefined,
    programArtifactPolicy,
    // Direct syscalls are off in these launches, as on the default backend.
    directAttachment: () => undefined,
    // With direct syscalls off no thread holds an in-thread kernel instance.
    failIfDirectWorkerHeldLock: () => false,
    releaseDirectThread() {},
    // This fixture has no platform clock transport.
    getWorkerRealtimeClock: () => undefined,
    workerMayStart() {
      // The launch acts on the answer before the next macrotask.
      setTimeout(observeLaunch);
      return disposition === "stale" ? disposition : disposition === "dead" ? 137 : "running";
    },
    settleRetiredChannelListeners,
    finalizeThreadExit,
  } satisfies Pick<CentralizedKernelWorker,
    "wasmModules" | "sharedLibraries" | "isExecHandoffActive" | "isProcessExecutionActive" | "attachThreadChannel" | "giveBackThreadSlot" |
    "getKernelAbiVersion" | "getKernelAbiContractDigest" | "getWorkerRealtimeClock" | "syscallSubmitModules" | "forkResumeStatus" | "retirementChecksModule" |
    "directAttachment" | "failIfDirectWorkerHeldLock" | "releaseDirectThread" | "programArtifactPolicy" |
    "workerMayStart" | "settleRetiredChannelListeners" | "finalizeThreadExit"
  >);
  const intentionallyTerminated = new WeakSet<object>();
  const diagnostics: HostDiagnostic[] = [];
  const endWorker = async (worker: WorkerHandle) => {
    intentionallyTerminated.add(worker);
    await worker.terminate().catch(() => {});
  };
  const programs: ProgramDriver<any> = new ProgramDriver<any>({
    kernel: () => kernelWorker as never,
    current: pid => processes.get(pid),
    takeThreads: pid => threads.take(pid),
    onEnding() {}, publishExit() {},
    endWorker: async (_pid, _info, thread) => {
      const { termination, worker } = thread as ThreadWorker;
      await (termination ?? endWorker(worker));
      return host === "node";
    },
    releaseViews: () => true,
    forget: pid => { processes.delete(pid); },
    onEnded() {}, onDetached() {}, onShutdownProgress() {}, launch() {}, observations,
    reportDiagnostic({ message }) { throw Error(message); },
  });
  const failed = vi.fn(needsProof ? async () => {} : programs.failed.bind(programs));
  const threads = new ThreadWorkers<any>({
    kernel: () => kernelWorker as never,
    images: processes,
    createWorker,
    endWorker,
    terminationProvesQuiescence: host === "node",
    intentionallyTerminated,
    handleVmInterruptTimer() {},
    programs: { failed }, observations,
    reportDiagnostic: diagnostic => { diagnostics.push(diagnostic); },
  });
  const pending = threads.launch({
    pid, tid, fnPtr: 1, argPtr: 0, stackPtr: 0, tlsPtr: 0, ctidPtr: 0, memory,
    slot: {
      id: 1,
      ...threadSlotAt(0, 4 * 65536, { offset: 0, byteLength: 65536 }),
      // Read while the slot is made ready.
      get forkSaveOffset() { exec("clone attachment"); return 65536; },
    },
  } as ThreadChannelAttachment);
  return { pending, launched, info, programModule, programBytes, functionImports, programArtifactPolicy, slots, threads, observations, events, createWorker, settleRetiredChannelListeners,
    attachThreadChannel, finalizeThreadExit, diagnostics, failed,
    get admitted() { return admitted; },
    /** End the process. It has no main Worker here; only its thread counts. */
    async retire(exec = false): Promise<boolean> {
      let exact: boolean;
      if (exec) {
        await programs.replaced(pid, info, true);
        ({ exact } = await programs.succeeded(pid, info));
      } else {
        await programs.exited(pid, 0);
        exact = (events.at(-1) as { leaseDisposition?: string }).leaseDisposition === "quiescent";
      }
      expect(memories.live).toEqual({ memories: 0, users: 0 });
      expect(facts.filter(({ kind }) => kind === "memoryEnded")).toHaveLength(1);
      return exact;
    },
  };
}

for (const host of ["node", "browser"] as const) for (const ptrWidth of [4, 8] as const) {
  it(`${host} actual clone stale-before-launch reclaims a sealed absent realm (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "stale");
    await expect(r.pending).rejects.toThrow("changed generation before thread Worker launch");
    await r.admitted.termination;
    expect(r.createWorker).not.toHaveBeenCalled();
    expect(r.slots.size).toBe(0);
    expect(r.admitted.workerAbsence?.proven).toBe(true);
    expect(r.admitted.workerQuiescence.settled).toBe(false);
    expect(r.admitted.execRetirement.settled).toBe(false);
    expect(r.threads.all()).toEqual([]);
    expect(r.settleRetiredChannelListeners).toHaveBeenCalledExactlyOnceWith(41, r.info.memory, CHANNEL);
    expect(r.admitted.worker.start()).toBe(false);
    await r.retire();
    expect(r.events.at(-1)).toMatchObject({ threads: 1, acknowledgedThreads: 0, absentThreads: 1,
      threadFences: "acknowledged-or-absent", leaseDisposition: "quiescent" });
  });

  it.each([false, true])(`${host} actual clone of a process that ended gets no Worker (${ptrWidth}, exec=%s)`, async (exec) => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "dead");
    await r.pending; await r.admitted.termination;
    expect(r.createWorker).not.toHaveBeenCalled();
    expect(r.slots.size).toBe(0);
    expect(r.admitted.workerAbsence?.proven).toBe(true);
    expect(r.admitted.workerQuiescence.settled).toBe(false);
    expect(r.admitted.execRetirement.settled).toBe(false);
    expect(r.admitted.worker.start()).toBe(false);
    expect(await r.retire(exec)).toBe(true);
    expect(r.events.at(-1)).toMatchObject({ threads: 1, acknowledgedThreads: 0, absentThreads: 1,
      threadFences: "acknowledged-or-absent", leaseDisposition: "quiescent" });
  });

  it(`${host} actual clone whose Worker the engine refused gives back its slot (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "constructor-failure",
      () => { throw Error("no room for a Worker"); });
    await expect(r.pending).rejects.toThrow("no room for a Worker");
    await r.admitted.termination;
    expect(r.createWorker).toHaveBeenCalledOnce();
    // No Worker got its memory.
    expect(r.admitted.workerAbsence?.proven).toBe(true);
    expect(r.slots.size).toBe(0);
    expect(r.threads.of(41)).toEqual([]);
    expect(await r.retire()).toBe(true);
  });

  it(`${host} actual clone listener accepts a real Worker terminal ACK without absence (${ptrWidth})`, async () => {
    let realm!: Worker;
    let release!: () => void;
    // This is a real disposable Node realm for both source listeners; it does
    // not claim to exercise a real browser or the normal guest/kernel build.
    const r = await actualCloneRetirementControl(host, ptrWidth, "started", () => {
      realm = new Worker(`const {parentPort}=require('node:worker_threads');parentPort.postMessage({type:'thread_ready',pid:41,tid:73});parentPort.once('message',()=>{parentPort.postMessage({type:'memory_quiescent',pid:41,tid:73});parentPort.close();});`, { eval: true });
      release = () => realm.postMessage("return from worker-main control");
      return realm as unknown as WorkerHandle;
    });
    try {
      await r.pending;
      const exited = once(realm, "exit");
      const ack = once(realm, "message");
      release(); await ack;
      await r.admitted.termination; await exited;
      expect(r.createWorker).toHaveBeenCalledOnce();
      expect(r.admitted.workerAbsence?.proven ?? false).toBe(false);
      expect(r.admitted.workerQuiescence.settled).toBe(true);
      expect(r.slots.size).toBe(0);
      await r.retire(); expect(r.events.at(-1)).toMatchObject({ acknowledgedThreads: 1, absentThreads: 0,
        threadFences: "acknowledged", leaseDisposition: "quiescent" });
    } finally { await realm?.terminate(); }
  });

  it(`${host} actual clone sends the program's function imports, so its Worker need not parse the program (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    expect(r.programArtifactPolicy).toHaveBeenCalledWith(r.programModule, r.programBytes, false);
    expect(r.createWorker.mock.calls[0]![0]).toMatchObject({ programFunctionImports: r.functionImports });
    r.createWorker.mock.results[0].value.simulateMessage({ type: "thread_ready", pid: 41, tid: 73 });
    await r.pending;
    r.createWorker.mock.results[0].value.simulateMessage({ type: "memory_quiescent", pid: 41, tid: 73 });
    await r.admitted.termination;
    await r.retire();
  });

  it(`${host} actual batch cancels a starting pthread until its realm acknowledges retirement (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    const retirement = r.retire();
    expect(isProcessWorkerStartupCanceled(r.admitted.startupPermit)).toBe(true);
    expect(r.admitted.workerQuiescence.settled).toBe(false);
    expect(r.admitted.workerAbsence.proven).toBe(false);
    r.createWorker.mock.results[0].value.simulateMessage({ type: "memory_quiescent", pid: 41, tid: 73 });
    expect(await retirement).toBe(true);
    await r.pending;
    expect(r.admitted.execRetirement.settled).toBe(false);
    expect(r.events.at(-1)).toMatchObject({ acknowledgedThreads: 1, absentThreads: 0,
      threadFences: "acknowledged", leaseDisposition: "quiescent" });
  });

  it(`${host} actual batch waits for the ACK of a started realm, and then for its thread (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    r.createWorker.mock.results[0].value.simulateMessage({ type: 'thread_ready', pid: 41, tid: 73 });
    await r.pending;
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      const retirement = r.retire(true);
      await vi.advanceTimersByTimeAsync(4_900);
      expect(r.events.some(event => event.kind === "retired")).toBe(false);
      await vi.advanceTimersByTimeAsync(1_000);
      // Only Node says that the thread has ended.
      expect(await retirement).toBe(host === "node");
    } finally { vi.useRealTimers(); }
    expect(r.admitted.workerAbsence.proven).toBe(false);
    expect(r.admitted.workerQuiescence.settled).toBe(false);
    expect(r.admitted.execRetirement.settled).toBe(false);
    expect(r.events.at(-1)).toMatchObject({ threads: 1, acknowledgedThreads: 0, absentThreads: 0,
      threadFences: "missing", leaseDisposition: host === "node" ? "quiescent" : "forced" });
  });

  it.each(["clone", "clone attachment"] as const)(
    `${host} actual clone gives an exec's new program no thread (${ptrWidth}, exec during %s)`, async step => {
      const r = await actualCloneRetirementControl(host, ptrWidth, "started", undefined, step);
      await expect(r.pending).rejects.toThrow(`Process 41 changed generation during ${step}`);
      // The kernel worker takes the slot back, with the thread.
      expect(r.slots.size).toBe(1);
      expect(r.attachThreadChannel).not.toHaveBeenCalled();
      expect(r.createWorker).not.toHaveBeenCalled();
      expect(r.threads.all()).toEqual([]);
    });

  it(`${host} actual clone counts only its own thread's terminal ACK (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    expect(r.createWorker).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      type: "centralized_thread_init", pid: 41, tid: 73, channelOffset: CHANNEL,
    }));
    const { simulateMessage } = r.createWorker.mock.results[0].value;
    const send = simulateMessage.bind(r.createWorker.mock.results[0].value);
    send({ type: "thread_ready", pid: 41, tid: 73 });
    await r.pending;
    send({ type: "memory_quiescent", pid: 41, tid: 74 });
    expect(r.admitted.termination).toBeUndefined();
    // A foreign pid still ends this thread, but proves nothing about it.
    send({ type: "memory_quiescent", pid: 99, tid: 73 });
    await r.admitted.termination;
    await r.retire();
    expect(r.events.at(-1)).toMatchObject({ threads: 1, acknowledgedThreads: 0, threadFences: "missing" });
  });

  it(`${host} actual clone ends a program that cannot go on without a lost thread (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started", undefined, undefined, true);
    await r.launched;
    const backing = r.createWorker.mock.results[0].value;
    backing.simulateMessage({ type: "thread_ready", pid: 41, tid: 73 });
    await r.pending;
    // Its Worker leaves without the message that proves it stopped.
    backing.simulateError(Error("the engine lost it"));
    await r.admitted.termination;
    const lost = [41, r.info, "workerLost", 139, undefined, "signal"];
    // Node knows that the thread has ended. A browser does not, so there the
    // memory of the thread stays taken, which alone would end the program.
    expect(r.failed.mock.calls).toEqual(host === "node" ? [lost] : [lost, [41, r.info, "workerLost", 139]]);
    expect(r.slots.size).toBe(host === "node" ? 0 : 1);
  });

  it.each([
    // No engine words a crash like this. The program must end all the same.
    ["the host broke", "workerLost", 139, "Kandelo does not know this failure"],
    ["RuntimeError: divide by zero", "arithmeticTrap", 136, "divide by zero"],
  ])(`${host} actual clone ends a program whose thread fails (${ptrWidth}): %s`, async (text, cause, status, note) => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    const backing = r.createWorker.mock.results[0].value;
    backing.simulateMessage({ type: "thread_ready", pid: 41, tid: 73 });
    await r.pending;
    backing.simulateMessage({ type: "error", pid: 41, tid: 73, message: text });
    expect(r.diagnostics).toEqual([expect.objectContaining({
      pid: 41, status, source: "thread worker failure", message: expect.stringContaining(note),
    })]);
    expect(r.finalizeThreadExit).toHaveBeenCalledExactlyOnceWith(41, 73, CHANNEL);
    expect(r.failed).toHaveBeenCalledExactlyOnceWith(41, r.info, cause, status, undefined, "signal");
    // Its Worker may still prove that it stopped.
    backing.simulateMessage({ type: "memory_quiescent", pid: 41, tid: 73 });
    await r.admitted.termination;
    expect(r.slots.size).toBe(0);
    await r.retire();
  });

  it(`${host} actual clone fails when its Worker does before the thread runs (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    const backing = r.createWorker.mock.results[0].value;
    backing.simulateMessage({ type: "error", pid: 41, tid: 73, message: "no table export\n    at worker" });
    await expect(r.pending).rejects.toThrow(/^no table export$/);
    // The program goes on without the thread it did not get.
    expect(r.failed).not.toHaveBeenCalled();
    expect(r.diagnostics).toEqual([expect.objectContaining({ pid: 41, status: undefined })]);
    backing.simulateMessage({ type: "memory_quiescent", pid: 41, tid: 73 });
    await r.admitted.termination;
    expect(r.slots.size).toBe(0);
    await r.retire();
  });
}
