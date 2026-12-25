import { WasmModuleCache } from "../src/wasm-module-cache";
import { SharedLibraries } from "../src/shared-libraries";
import { expect, it, vi } from "vitest";
import { createWorkerAbsence, DeferredWorkerHandle } from "../src/deferred-worker-handle";
import type { WorkerAbsence } from "../src/deferred-worker-handle";
import { readFileSync } from "node:fs";
import { Worker } from "node:worker_threads";
import { once } from "node:events";
import ts from "typescript";
import {
  createProcessWorkerStartupPermit,
  createThreadWorkerReadiness,
  createWorkerQuiescence,
  isProcessWorkerStartupCanceled,
  type WorkerQuiescence,
} from "../src/worker-quiescence";
import { removeThreadWorkerRegistryEntry } from "../src/thread-worker-disposition";
import { ThreadExitCoordinator } from "../src/thread-exit-coordinator";
import { isCurrentProcessGeneration } from "../src/kernel-worker";
import { retryKernelEntryResult, retryKernelEntryResultForGeneration } from "../src/kernel-entry-retry";
import { ProcessGenerationObservations, type ProcessGenerationEventData } from "../src/process-generation-observation";
import type { WorkerHandle } from "../src/worker-adapter";
import { ProcessMemoryAllocator, type ProcessMemoryRetirementNotice } from "../src/process-memory";
import { ProgramDriver, type ProgramThreadWorker } from "../src/program-driver";
import {
  type CentralizedKernelWorker,
} from "../src/kernel-worker";
import { MockWorkerAdapter } from "../src/worker-adapter";
import {
  ABI_VERSION,
} from "../src/generated/abi";
import { patchWasmForThread } from "../src/worker-main";
import { decidingKernel } from "./support/program-driver-fixture";
import { kernelSyscallSubmitModules } from "./support/syscall-submit-module";

const syscallSubmit = await kernelSyscallSubmitModules();
const forkResumeStatus = new SharedArrayBuffer(4);

interface CloneThreadRetirementControl {
  worker: DeferredWorkerHandle;
  workerAbsence: WorkerAbsence;
  workerQuiescence: WorkerQuiescence;
  execRetirement: WorkerQuiescence;
  startupPermit: Int32Array;
  termination?: Promise<void>;
}

/** Executes the actual entry functions without importing an auto-starting
 * kernel realm. Only platform dependencies are doubled; function bodies and
 * the DeferredWorkerHandle/ownership observers are the production sources.
 * The real driver and kernel end the process. */
async function actualCloneRetirementControl(
  host: "node" | "browser", ptrWidth: 4 | 8,
  disposition: "stale" | "deferred" | "started-stale" | "constructor-failure" | "termination-failure" | "started",
  factory?: () => WorkerHandle,
) {
  const entryRoot = process.env.KANDELO_WORKER_ABSENCE_ENTRY_ROOT;
  const url = entryRoot ? new URL(`file://${entryRoot}/host/src/${host}-kernel-worker-entry.ts`)
    : new URL(`../src/${host}-kernel-worker-entry.ts`, import.meta.url);
  const source = ts.createSourceFile(url.pathname, readFileSync(url, "utf8"), ts.ScriptTarget.Latest, true);
  const functions = ["handleClone", "terminateTrackedWorker", "takeThreadWorkers"].map(name => {
    const fn = source.statements.find((node): node is ts.FunctionDeclaration =>
      ts.isFunctionDeclaration(node) && node.name?.text === name);
    if (!fn) throw Error(`missing actual ${host} ${name}`);
    return fn.getText(source);
  }).join("\n");
  const code = ts.transpileModule(functions, { compilerOptions: { target: ts.ScriptTarget.ES2022 } }).outputText;
  const pid = 41, tid = 73;
  const retirementNotices: ProcessMemoryRetirementNotice[] = [];
  let observeRetirement!: () => void;
  const retirementObserved = new Promise<void>(resolve => { observeRetirement = resolve; });
  const allocator = new ProcessMemoryAllocator({ maxMemories: 1, maxTotalBytes: 4 * 65536,
    retirementPressureHook: notice => { retirementNotices.push(notice); observeRetirement(); } });
  const memoryLease = allocator.acquire({ ptrWidth, initialPages: 4, maximumPages: 4 });
  const memory = memoryLease.memory;
  const slots = new Set<number>(), events: ProcessGenerationEventData[] = [];
  // The mocked Worker never executes the module. Clone admission still
  // compiles a real Wasm module through the same cache as the host entry.
  const programBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0]).buffer;
  const info = { memory, memoryLease, programBytes, ptrWidth, channelOffset: 0,
    externrefGeneration: { id: 1 }, memoryRetirementSafe: true,
    threadAllocator: {
      allocate() { slots.add(1); return { basePage: 1, slotStartPage: 1, channelOffset: 65536, tls: { offset: 0, byteLength: 0 }, slotByteLength: 262144 }; },
      free(page: number) { expect(slots.delete(page)).toBe(true); },
    },
  };
  const processes = new Map([[pid, info]]), threadWorkers = new Map<number, CloneThreadRetirementControl[]>();
  const observations = new ProcessGenerationObservations(event => events.push(event));
  observations.enable(); observations.admit(pid, info, 1);
  const createWorker = vi.fn(factory ?? (() => new MockWorkerAdapter().createWorker({})));
  const settleRetiredChannelListeners = vi.fn(async () => {});
  let observeLaunch!: () => void;
  const launched = new Promise<void>(resolve => { observeLaunch = resolve; });
  let start!: () => void, cancel!: () => void, admitted!: CloneThreadRetirementControl;
  const originalAdmission = observations.threadAdmitted.bind(observations);
  observations.threadAdmitted = (generation, thread) => {
    admitted = thread as CloneThreadRetirementControl; originalAdmission(generation, thread);
  };
  const kernelWorker = Object.assign(await decidingKernel(), {
    wasmModules: new WasmModuleCache(),
    // No program in the fixture loads a library.
    sharedLibraries: new SharedLibraries({
      version: async () => 0, read: async () => null, admitTranslation: async () => undefined,
    }),
    isExecHandoffActive: () => false,
    isProcessExecutionActive: () => true,
    attachThreadChannel() {},
    getKernelAbiVersion: () => ABI_VERSION,
    getKernelAbiContractDigest: () => null,
    syscallSubmitModules: () => syscallSubmit,
    forkResumeStatus: () => forkResumeStatus,
    // Only a JavaScriptCore host has a rewriter.
    retirementChecksModule: () => undefined,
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
    finalizeThreadExit() {},
    failDeferredCloneLaunch: () => true,
  } satisfies Pick<CentralizedKernelWorker,
    "wasmModules" | "sharedLibraries" | "isExecHandoffActive" | "isProcessExecutionActive" | "attachThreadChannel" |
    "getKernelAbiVersion" | "getKernelAbiContractDigest" | "getWorkerRealtimeClock" | "syscallSubmitModules" | "forkResumeStatus" | "retirementChecksModule" |
    "directAttachment" | "releaseDirectThread" |
    "startProcessWorkerWhenRunnable" | "settleRetiredChannelListeners" | "finalizeThreadExit" |
    "failDeferredCloneLaunch"
  >);
  const deps = {
    processes, threadWorkers, threadedProcessPids: new Set(),
    threadModuleCache: new Map<number, WebAssembly.Module>(),
    kernelWorker, patchWasmForThread,
    isCurrentProcessGeneration, retryKernelEntryResult, retryKernelEntryResultForGeneration,
    DeferredWorkerHandle, createWorkerAbsence, createWorkerQuiescence, createThreadWorkerReadiness, removeThreadWorkerRegistryEntry,
    createProcessWorkerStartupPermit,
    threadExits: new ThreadExitCoordinator(),
    forkHostImportOwnerRuntime: { createWorker: () => ({ init: {}, close() {} }) }, bindForkHostImports() {},
    workerAdapter: { createWorker }, generationObservations: observations,
    intentionallyTerminated: new WeakSet(), forkHostImportsByWorker: new WeakMap(), workerTeardowns: new Set(),
    // The entry's in-thread kernel registry; empty while direct syscalls are off.
    directThreadWorkers: new WeakMap(),
    delay: (ms: number) => new Promise(resolve => setTimeout(resolve, ms)),
    THREADED_WORKER_TERMINATION_SETTLE_MS: 250,
  };
  const actual = new Function(...Object.keys(deps), code + "\nreturn {clone:handleClone,take:takeThreadWorkers,terminate:terminateTrackedWorker};")(...Object.values(deps));
  const clone = actual.clone;
  const pending: Promise<void> = clone({ pid, tid, fnPtr: 1, argPtr: 0, stackPtr: 0, tlsPtr: 0, ctidPtr: 0, memory });
  const programs = new ProgramDriver<any>({
    kernel: () => kernelWorker as never,
    current: pid => processes.get(pid),
    takeThreads: pid => actual.take(pid) as ProgramThreadWorker[],
    onEnding() {}, publishExit() {},
    endWorker: async (_pid, _info, thread) => {
      const { termination, worker } = thread as unknown as CloneThreadRetirementControl;
      await (termination ?? actual.terminate(worker));
    },
    releaseViews: () => info.memoryRetirementSafe,
    forget: pid => { processes.delete(pid); },
    onEnded() {}, onDetached() {}, onShutdownProgress() {}, observations,
    reportDiagnostic({ message }) { throw Error(message); },
  });
  return { pending, launched, info, slots, threadWorkers, observations, events, createWorker, settleRetiredChannelListeners,
    retirementNotices,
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
    expect(r.info.memoryRetirementSafe).toBe(true);
    expect(r.slots.size).toBe(0);
    expect(r.admitted.workerAbsence?.proven).toBe(true);
    expect(r.admitted.workerQuiescence.settled).toBe(false);
    expect(r.admitted.execRetirement.settled).toBe(false);
    expect(r.threadWorkers.size).toBe(0);
    expect(r.settleRetiredChannelListeners).toHaveBeenCalledExactlyOnceWith(41, r.info.memory, 65536);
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
      if (host === "browser") {
        expect(r.info.memoryRetirementSafe).toBe(false);
        expect(r.slots.size).toBe(1);
      } else if (mode !== "started-stale") {
        expect(r.slots.size).toBe(1);
        expect(r.threadWorkers.get(41)).toContain(r.admitted);
        expect(DeferredWorkerHandle.hasCompletedBackingTermination(r.admitted.worker)).toBe(false);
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

}
