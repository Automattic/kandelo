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
import { ProcessMemoryAllocator, type ProcessMemoryRetirementNotice } from "../src/process-memory";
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
  disposition: "stale" | "deferred" | "started-stale" | "constructor-failure" | "termination-failure" | "started",
  factory?: () => WorkerHandle,
  /** When another thread's exec replaces the program. */
  execDuring?: "clone" | "clone allocation" | "clone attachment",
  slotAddress = 0,
) {
  let replaced = false;
  const exec = (step: typeof execDuring) => { replaced ||= step === execDuring; };
  const pid = 41, tid = 73;
  const retirementNotices: ProcessMemoryRetirementNotice[] = [];
  let observeRetirement!: () => void;
  const retirementObserved = new Promise<void>(resolve => { observeRetirement = resolve; });
  const allocator = new ProcessMemoryAllocator({ maxMemories: 1, maxTotalBytes: 4 * 65536,
    retirementPressureHook: notice => { retirementNotices.push(notice); observeRetirement(); } });
  const memoryLease = allocator.acquire({ ptrWidth, initialPages: 4, maximumPages: 4 });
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
    externrefGeneration: { id: 1 }, libraries: [], secureExec: false,
  };
  const processes = new Map<number, any>([[pid, info]]);
  const observations = new ProcessGenerationObservations(event => events.push(event));
  observations.enable(); observations.admit(pid, info, 1);
  const createWorker = vi.fn((_init: unknown): any => factory?.() ?? new MockWorkerAdapter().createWorker({}));
  const settleRetiredChannelListeners = vi.fn(async () => {});
  let observeLaunch!: () => void;
  const launched = new Promise<void>(resolve => { observeLaunch = resolve; });
  let start!: () => void, cancel!: () => void, admitted!: ThreadWorker;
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
    isProcessExecutionActive: () => { exec("clone allocation"); return execDuring !== "clone"; },
    attachThreadChannel,
    giveBackThreadSlot(_pid, id) { expect(slots.delete(id)).toBe(true); },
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
    releaseDirectThread() {},
    // This fixture has no platform clock transport.
    getWorkerRealtimeClock: () => undefined,
    startProcessWorkerWhenRunnable(_pid, _memory, launch, stop) {
      start = launch;
      cancel = stop;
      observeLaunch();
      if (disposition === "started-stale" || disposition === "termination-failure" || disposition === "started") {
        launch();
        return disposition === "started" ? "started" : "stale";
      }
      if (disposition === "constructor-failure") {
        launch();
        throw Error("constructor must throw");
      }
      return disposition;
    },
    settleRetiredChannelListeners,
    finalizeThreadExit,
    failDeferredCloneLaunch: () => true,
  } satisfies Pick<CentralizedKernelWorker,
    "wasmModules" | "sharedLibraries" | "isExecHandoffActive" | "isProcessExecutionActive" | "attachThreadChannel" | "giveBackThreadSlot" |
    "getKernelAbiVersion" | "getKernelAbiContractDigest" | "getWorkerRealtimeClock" | "syscallSubmitModules" | "forkResumeStatus" | "retirementChecksModule" |
    "directAttachment" | "releaseDirectThread" | "programArtifactPolicy" |
    "startProcessWorkerWhenRunnable" | "settleRetiredChannelListeners" | "finalizeThreadExit" |
    "failDeferredCloneLaunch"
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
    },
    releaseViews: () => true,
    forget: pid => { processes.delete(pid); },
    onEnded() {}, onDetached() {}, onShutdownProgress() {}, observations,
    reportDiagnostic({ message }) { throw Error(message); },
  });
  const threads = new ThreadWorkers<any>({
    kernel: () => kernelWorker as never,
    images: processes,
    createWorker,
    endWorker,
    terminationProvesQuiescence: host === "node",
    intentionallyTerminated,
    forkHostImports: () => ({ createWorker: () => ({ init: {}, close() {} }) }) as never,
    bindForkHostImports() {}, dispatchForkHostImport() {}, handleVmInterruptTimer() {},
    programs, observations,
    reportDiagnostic: diagnostic => { diagnostics.push(diagnostic); },
  });
  const pending = threads.launch({
    pid, tid, fnPtr: 1, argPtr: 0, stackPtr: 0, tlsPtr: 0, ctidPtr: 0, memory,
    slot: {
      id: 1,
      ...threadSlotAt(slotAddress, 4 * 65536, { offset: 0, byteLength: 65536 }),
      // Read while the slot is made ready.
      get forkSaveOffset() { exec("clone attachment"); return 65536; },
    },
  } as ThreadChannelAttachment);
  return { pending, launched, info, programModule, programBytes, functionImports, programArtifactPolicy, slots, threads, observations, events, createWorker, settleRetiredChannelListeners,
    attachThreadChannel, finalizeThreadExit, diagnostics, retirementNotices,
    get admitted() { return admitted; }, start: () => start(), cancel: () => cancel(),
    /** End the process. It has no main Worker here; only its thread counts. */
    async retire(exec = false): Promise<boolean> {
      let exact: boolean;
      if (exec) {
        await programs.replaced(pid, info, true);
        ({ exact } = await programs.succeeded(pid, info));
      } else {
        await programs.exited(pid, 0);
        exact = memoryLease.executionOwner.snapshot().forced === false;
      }
      // The diagnostic hook intentionally runs on a later timer turn.
      // Await its event rather than assuming lease commit ran the timer.
      await retirementObserved;
      expect(memoryLease.executionOwner.snapshot()).toMatchObject({ retired: true, forced: !exact });
      expect(allocator.getRetirementStats()).toMatchObject({ liveMemories: 0, liveAliases: 0, observedRetirements: 1 });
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
    r.start(); expect(r.createWorker).not.toHaveBeenCalled();
    await r.retire();
    expect(r.events.at(-1)).toMatchObject({ threads: 1, acknowledgedThreads: 0, absentThreads: 1,
      threadFences: "acknowledged-or-absent", leaseDisposition: "quiescent" });
    expect(r.retirementNotices).toMatchObject([{ retirementMode: "quiescent", ptrWidth }]);
  });

  it(`${host} actual deferred clone cancellation seals before a later continue (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "deferred");
    await r.launched;
    expect(r.createWorker).not.toHaveBeenCalled();
    r.cancel(); await r.pending; await r.admitted.termination;
    expect(r.slots.size).toBe(0);
    expect(r.admitted.workerAbsence?.proven).toBe(true);
    r.start(); expect(r.createWorker).not.toHaveBeenCalled();
    expect(r.admitted.workerQuiescence.settled).toBe(false);
    await r.retire();
  });

  it.each(["started-stale", "constructor-failure", "termination-failure"] as const)(
    `${host} actual clone %s cannot be reported as absence (${ptrWidth})`, async mode => {
      const r = await actualCloneRetirementControl(host, ptrWidth, mode, mode === "constructor-failure"
        ? () => { throw Error("published then threw"); }
        : mode === "termination-failure" ? () => {
            const backing = new MockWorkerAdapter().createWorker({});
            vi.spyOn(backing, "terminate").mockRejectedValue(Error("native termination failed"));
            return backing;
          } : undefined);
      await expect(r.pending).rejects.toThrow(mode === "constructor-failure" ? "published then threw" : "changed generation");
      await r.admitted.termination;
      expect(r.createWorker).toHaveBeenCalledOnce();
      expect(r.admitted.workerAbsence?.proven ?? false).toBe(false);
      expect(r.admitted.workerQuiescence.settled).toBe(false);
      expect(r.admitted.execRetirement.settled).toBe(false);
      if (host === "browser" || mode !== "started-stale") {
        // Its memory is not used again, and the program still counts it.
        expect(r.slots.size).toBe(1);
        expect(r.threads.of(41)).toContain(r.admitted);
      } else {
        expect(r.slots.size).toBe(0);
        expect(r.threads.of(41)).toEqual([]);
      }
      // Node joined the Worker that was started; nothing else proves an end.
      expect(await r.retire()).toBe(host === "node" && mode === "started-stale"); expect(r.events.at(-1)).toMatchObject({ acknowledgedThreads: 0, absentThreads: 0, threadFences: "missing" });
    },
  );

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

  it.each([false, true])(`${host} actual batch seals a deferred clone without forging exec or memory ACKs (${ptrWidth}, exec=%s)`, async requireExec => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "deferred");
    await r.launched;
    expect(await r.retire(requireExec)).toBe(true);
    await r.pending;
    expect(r.createWorker).not.toHaveBeenCalled();
    expect(r.admitted.workerAbsence.proven).toBe(true);
    expect(r.admitted.workerQuiescence.settled).toBe(false);
    expect(r.admitted.execRetirement.settled).toBe(false);
    r.start(); expect(r.createWorker).not.toHaveBeenCalled();
    expect(r.retirementNotices).toMatchObject([{ retirementMode: "quiescent", ptrWidth }]);
    expect(r.events.at(-1)).toMatchObject({ threads: 1, acknowledgedThreads: 0, absentThreads: 1,
      threadFences: "acknowledged-or-absent", leaseDisposition: "quiescent" });
  });

  it(`${host} actual clone sends the program's function imports, so its Worker need not parse the program (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    expect(r.programArtifactPolicy).toHaveBeenCalledWith(r.programModule, r.programBytes);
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

  it(`${host} actual batch retains forced retirement after a started realm has no ACK (${ptrWidth})`, async () => {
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
      expect(await retirement).toBe(false);
    } finally { vi.useRealTimers(); }
    expect(r.admitted.workerAbsence.proven).toBe(false);
    expect(r.admitted.workerQuiescence.settled).toBe(false);
    expect(r.admitted.execRetirement.settled).toBe(false);
    expect(r.retirementNotices).toMatchObject([{ retirementMode: "forced", ptrWidth }]);
    expect(r.events.at(-1)).toMatchObject({ threads: 1, acknowledgedThreads: 0, absentThreads: 0,
      threadFences: "missing", leaseDisposition: "forced" });
  });

  it.each(["clone", "clone allocation", "clone attachment"] as const)(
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
    // The thread belongs to the image that made it, for forked externrefs too.
    expect(r.createWorker).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      type: "centralized_thread_init", pid: 41, tid: 73, externrefGenerationId: 1, channelOffset: CHANNEL,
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

  it(`${host} actual clone reports a slot it cannot make ready and a thread that fails (${ptrWidth})`, async () => {
    const full = await actualCloneRetirementControl(host, ptrWidth, "started", undefined, undefined, 65536);
    await expect(full.pending).rejects.toThrow();
    expect(full.diagnostics).toEqual([
      { pid: 41, source: "clone allocation", message: expect.stringContaining("pid=41") },
    ]);
    expect(full.createWorker).not.toHaveBeenCalled();

    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    const backing = r.createWorker.mock.results[0].value;
    backing.simulateMessage({ type: "thread_ready", pid: 41, tid: 73 });
    await r.pending;
    backing.simulateMessage({ type: "error", pid: 41, tid: 73, message: "the host broke" });
    expect(r.diagnostics).toEqual([expect.objectContaining({
      pid: 41, status: undefined, source: "thread worker failure", message: expect.stringContaining("the host broke"),
    })]);
    // Whoever joins the thread goes on. Its Worker may still prove it stopped.
    expect(r.finalizeThreadExit).toHaveBeenCalledExactlyOnceWith(41, 73, CHANNEL);
    expect(r.admitted.termination).toBeUndefined();
    backing.simulateMessage({ type: "memory_quiescent", pid: 41, tid: 73 });
    await r.admitted.termination;
    expect(r.slots.size).toBe(0);
    await r.retire();
  });
}
