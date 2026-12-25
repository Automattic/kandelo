import { threadSlotAt } from "../src/thread-slots";
import { WasmModuleCache } from "../src/wasm-module-cache";
import { SharedLibraries } from "../src/shared-libraries";
import { readFileSync } from "node:fs";
import { Worker } from "node:worker_threads";
import { once } from "node:events";
import ts from "typescript";
import { describe, expect, it, vi } from "vitest";
import { DeferredWorkerHandle, createWorkerAbsence } from "../src/deferred-worker-handle";
import { createWorkerQuiescence, prepareProcessWorkerAbsence, sealProcessWorkerAbsence } from "../src/worker-quiescence";
import { MockWorkerHandle, type WorkerHandle } from "../src/worker-adapter";
import { ProcessMemoryAllocator, acquireForkMemoryClone, FORK_SAVE_BUFFER_SIZE } from "../src/process-memory";
import { prepareChannel } from "../src/process-memory-views";
import { ProcessGenerationObservations, type ProcessGenerationEventData } from "../src/process-generation-observation";
import {
  ForkReplayGateCoordinator, ForkReplayWorkerStartupError, observeForkReplayWorker,
  waitForForkReplayRetirement,
} from "../src/fork-replay-gate";
import { formatHostErrorDiagnostic } from "../src/host-diagnostic";
import { VforkLifetimeCoordinator, VforkAddressSpaceBusyError } from "../src/vfork-lifetime";
import { ProgramDriver } from "../src/program-driver";
import { programWorkerEvents } from "../src/program-worker-events";
import { hostProcessFailureExitStatus, signalExitStatus } from "../src/trap-signals";
import { ABI_VERSION } from "../src/generated/abi";
import type { CentralizedKernelWorker } from "../src/kernel-worker";
import { decidingKernel } from "./support/program-driver-fixture";
import { kernelSyscallSubmitModules } from "./support/syscall-submit-module";

const syscallSubmit = await kernelSyscallSubmitModules();
const forkResumeStatus = new SharedArrayBuffer(4);

const PAGE = 65536, PARENT = 41, CHILD = 73;
type Host = "node" | "browser";
type Mode = "dead" | "stale" | "deferred" | "started" | "constructor-failure" | "started-stale";

/** Actual entry bodies, DeferredWorkerHandle and program driver, with the
 * real kernel's decisions about ending and bounded platform dependencies. No normal guest/kernel is built or claimed by these controls. */
async function actualMainLaunchControl(host: Host, ptrWidth: 4 | 8, vfork: boolean, mode: Mode,
  factory?: () => WorkerHandle) {
  const url = new URL(`../src/${host}-kernel-worker-entry.ts`, import.meta.url);
  const source = ts.createSourceFile(url.pathname, readFileSync(url, "utf8"), ts.ScriptTarget.Latest, true);
  const names = ["handleOrdinaryFork", "handleVfork", "terminateTrackedWorker", "registerObservedProcess"];
  const functions = names.map(name => {
    const found = source.statements.find((node): node is ts.FunctionDeclaration => ts.isFunctionDeclaration(node) && node.name?.text === name);
    if (!found) throw Error(`missing actual ${host} ${name}`);
    return found.getText(source);
  }).join("\n");
  const code = ts.transpileModule(functions, {compilerOptions: {target: ts.ScriptTarget.ES2022}}).outputText;
  const allocator = new ProcessMemoryAllocator({maxMemories: 2, maxTotalBytes: 8 * PAGE, retirementBackpressureMs: 0});
  const parentLease = allocator.acquire({ptrWidth, initialPages: 4, maximumPages: 4});
  const memory = parentLease.memory;
  const events: ProcessGenerationEventData[] = [];
  const observations = new ProcessGenerationObservations(event => events.push(event)); observations.enable();
  const parent = {memory, memoryLease: parentLease, ptrWidth, programBytes: new ArrayBuffer(0),
    programModule: new WebAssembly.Module(Uint8Array.of(0, 0x61, 0x73, 0x6d, 1, 0, 0, 0)), libraries: [],
    channelOffset: PAGE, argv: [], externrefGeneration: {id: 1},
    layout: {channelOffset: PAGE, maximumPages: 4, maxAddr: 4 * PAGE, mmapBase: 3 * PAGE},
    threadSlots: {threads: 0, tlsByteLength: 0, tlsAlignment: 1},
  };
  const processes = new Map<number, any>([[PARENT, parent]]);
  const lifetime = new VforkLifetimeCoordinator<any>();
  const preflight = Promise.withResolvers<void>();
  let generation: any;
  const actualAdmit = observations.admit.bind(observations);
  observations.admit = (pid, info, id) => {
    generation = info;
    return actualAdmit(pid, info, id);
  };
  let start!: () => void, cancel!: () => void;
  let backing: WorkerHandle | undefined;
  let replay!: ForkReplayGateCoordinator;
  let teardownSnapshot: {mainAck: boolean; execAck: boolean; absent: boolean} | undefined;
  const createWorker = vi.fn(() => {
    if (mode === "constructor-failure") throw Error("factory entered and failed");
    backing = factory?.() ?? new MockWorkerHandle(); return backing;
  });
  const consumedLeases = new WeakSet<object>();
  let actual: any;
  const programs = new ProgramDriver<any>({
    kernel: () => kernelWorker as never,
    current: pid => processes.get(pid),
    takeThreads: () => [],
    onEnding() {
      teardownSnapshot = {mainAck: generation.workerQuiescence.settled, execAck: generation.execRetirement.settled,
        absent: generation.workerAbsence?.proven ?? false};
    },
    publishExit() {},
    endWorker: (_pid, info) => actual.terminate(info.worker),
    releaseViews: () => true,
    forget: pid => {processes.delete(pid);},
    onEnded(_pid, info, {exact, reason}) {
      consumedLeases.add(info.memoryLease);
      const phase = lifetime.phaseForChild(info); if (phase === undefined || reason === undefined) return;
      if (!exact) lifetime.requireAddressSpaceContainment(info, Error("no exact fence"));
      else if (phase === "starting") lifetime.completeWithoutBorrow(info, reason === "exit" ? "exit" : "signal");
      else lifetime.completeAfterExactTeardown(info, reason);
    },
    onDetached() {}, onShutdownProgress() {}, observations,
    reportDiagnostic({message}) {throw Error(message);},
  });
  const retireActual = () => programs.exited(CHILD, 0, "exit", generation);
  const kernelWorker = Object.assign(await decidingKernel(), {
    deactivateProcess: (pid: number, expected?: WebAssembly.Memory) =>
      !processes.has(pid) || processes.get(pid)?.memory === expected,
    wasmModules: new WasmModuleCache(),
    // No program in the fixture loads a library.
    sharedLibraries: new SharedLibraries({
      version: async () => 0, read: async () => null, admitTranslation: async () => undefined,
    }),
    shouldLaunchPendingChild: () => true,
    registerProcess() {},
    inheritProcessSharedMappings() {},
    reserveHostRegionAt: (_pid, address) => address,
    processSecureExec: () => false,
    getKernelAbiVersion: () => ABI_VERSION,
    getKernelAbiContractDigest: () => null,
    syscallSubmitModules: () => syscallSubmit,
    forkResumeStatus: () => forkResumeStatus,
    // No Worker in the fixture compiles a resume module.
    forkResumeModules: () => undefined,
    // Only a JavaScriptCore host has a rewriter.
    retirementChecksModule: () => undefined,
    // The fixture launches no compiled program module, so there is no
    // checked artifact policy to send.
    programArtifactPolicy: () => undefined,
    // The fixture has no platform clock transport.
    getWorkerRealtimeClock: () => undefined,
    // Direct syscalls are off in these launches, as on the default backend.
    directAttachment: () => undefined,
    finalizePendingChildTermination: () => 0,
    startProcessWorkerWhenRunnable(_pid, _memory, launch, stop) {
      start = launch;
      cancel = stop;
      preflight.resolve();
      if (mode === "dead" || mode === "stale") {
        stop();
        return mode;
      }
      if (mode === "deferred") return mode;
      launch();
      if (backing instanceof MockWorkerHandle) backing.simulateMessage({type: "fork_replay_ready", pid: CHILD});
      return mode === "started-stale" ? "stale" : "started";
    },
  } satisfies Pick<CentralizedKernelWorker,
    "wasmModules" | "sharedLibraries" | "shouldLaunchPendingChild" | "registerProcess" | "inheritProcessSharedMappings" |
    "reserveHostRegionAt" | "processSecureExec" | "getKernelAbiVersion" | "getKernelAbiContractDigest" | "syscallSubmitModules" | "forkResumeStatus" | "forkResumeModules" | "retirementChecksModule" |
    "getWorkerRealtimeClock" | "finalizePendingChildTermination" | "deactivateProcess" | "startProcessWorkerWhenRunnable"
  >);
  const intentionallyTerminated = new WeakSet<object>();
  const deps = {
    processes, processMemoryAllocator: allocator, sampleProcessMemoryStats: () => undefined, vforkMechanismTraceEnabled: false,
    programs, prepareProcessWorkerAbsence, sealProcessWorkerAbsence,
    traceVforkMechanism() {}, injectVforkWorkerStartFailure: false, injectedVforkWorkerStartFailure: false, acquireForkMemoryClone, DeferredWorkerHandle, createWorkerAbsence, createWorkerQuiescence,
    ForkReplayGateCoordinator, ForkReplayWorkerStartupError, formatHostErrorDiagnostic, formatError: formatHostErrorDiagnostic,
    waitForForkReplayRetirement, VforkAddressSpaceBusyError, observeForkReplayWorker: (gate: ForkReplayGateCoordinator, ...rest: any[]) => {
      replay = gate; (observeForkReplayWorker as any)(gate, ...rest);
    },
    retryKernelEntryResult: async (operation: () => unknown) => operation(), waitForProcessTeardowns: async () => {},
    prepareChannel, FORK_SAVE_BUFFER_SIZE, WASM_PAGE_SIZE: PAGE, PAGE_SIZE: PAGE, PROCESS_FORK_MODE_VFORK: 1, hostProcessFailureExitStatus,
    kernelWorker,
    externrefProcessOwner: {generationId: (value: {id: number}) => value.id, forkGenerationFromContinuation: () => ({generation: {id: 2}}), releaseGeneration: vi.fn()},
    forkHostImportOwnerRuntime: {createWorker: () => ({init: {}, close() {}})}, bindForkHostImports() {},
    workerAdapter: {createWorker}, allocateProcessGeneration: () => 2,
    borrowVforkWorkspace: async () => ({parentPid: PARENT, released: false,
      slot: {id: 1, ...threadSlotAt(0, 4 * PAGE, {offset: 0, byteLength: PAGE})}}),
    returnVforkWorkspace: vi.fn(),
    observeProcessGenerations: true,
    vforkLifetimes: lifetime, generationObservations: observations, intentionallyTerminated, directThreadWorkers: new WeakMap(), forkHostImportsByWorker: new WeakMap(),
    workerTeardowns: new Set(),
    vmInterruptTimers: {clear() {}}, threadedProcessPids: new Set(), post() {}, reportHostDiagnostic: vi.fn(),
    listenToProgramWorker: programWorkerEvents<any>({
      kernel: () => kernelWorker as never, current: pid => processes.get(pid), intentionallyTerminated, programs, observations,
      vforkPhase: info => lifetime.phaseForChild(info), traceVfork() {}, handleVmInterruptTimer() {}, dispatchForkHostImport() {},
      reportDiagnostic({message}) {throw Error(message);},
    }).listen,
    finishVforkDisposition: async (_disposition: unknown, info: any) => [info.channelOffset],
    signalExitStatus,
  };
  actual = new Function(...Object.keys(deps), code + "\nreturn {fork:handleOrdinaryFork,vfork:handleVfork,terminate:terminateTrackedWorker};")(...Object.values(deps));
  const continuation = {kind: "main", forkBufAddr: 3 * PAGE + 32};
  const pending: Promise<number[]> = vfork
    ? actual.vfork(PARENT, CHILD, memory, continuation, {prefixBytes: 32, scratchBytes: 0}, () => {})
    : actual.fork(PARENT, CHILD, 0, memory, continuation);
  // Surface an early launch error to tests that wait for the preflight gate.
  const preflightReached = Promise.race([
    preflight.promise,
    pending.then(() => { throw new Error("Worker launch completed before its preflight"); }),
  ]);
  // Some cases only await the launch itself.
  void preflightReached.catch(() => {});
  return {pending, preflight: preflightReached, get generation() {return generation;}, get backing() {return backing;}, get replay() {return replay;},
    get teardownSnapshot() {return teardownSnapshot;}, events, observations, lifetime, processes, createWorker,
    start: () => start(), cancel: () => cancel(), terminate: () => actual.terminate(generation.worker), retire: retireActual,
    async cleanup() {
      if (generation) await actual.terminate(generation.worker); else await backing?.terminate();
      if (generation && !consumedLeases.has(generation.memoryLease)) generation.memoryLease.releaseAfterForcedTermination();
      parentLease.releaseAfterForcedTermination(); allocator.clear();
    },
  };
}

for (const host of ["node", "browser"] as const) for (const width of [4, 8] as const) {
  describe(`${host} actual main launch (${width})`, () => {
    for (const vfork of [false, true]) {
      it(`${vfork ? "vfork" : "fork"} dead-before-start never invents a main ACK`, async () => {
        const r = await actualMainLaunchControl(host, width, vfork, "dead");
        try {
          await r.pending;
          expect(r.createWorker).not.toHaveBeenCalled();
          expect(r.events).toContainEqual({kind: "admitted", pid: CHILD, executionId: 2});
          expect(r.teardownSnapshot).toMatchObject({mainAck: false, execAck: false});
          expect(r.generation.workerQuiescence.settled).toBe(false);
          expect(r.generation.workerAbsence?.proven).toBe(true);
          expect(r.events.at(-1)).toMatchObject({kind: "retired", mainFence: "missing", mainAbsent: true, leaseDisposition: "quiescent"});
          expect(r.generation.worker.start()).toBe(false); expect(r.createWorker).not.toHaveBeenCalled();
        } finally {await r.cleanup();}
      });

      it(`${vfork ? "vfork" : "fork"} attempted factory failure cannot prove absence or ACK`, async () => {
        const r = await actualMainLaunchControl(host, width, vfork, "constructor-failure");
        try {
          if (vfork) await r.pending; else await expect(r.pending).rejects.toThrow("factory entered and failed");
          expect(r.createWorker).toHaveBeenCalledOnce();
          expect(r.generation.workerQuiescence.settled).toBe(false);
          expect(r.generation.execRetirement.settled).toBe(false);
          expect(DeferredWorkerHandle.sealNeverStarted(r.generation.worker)).toBe(false);
        } finally {await r.cleanup();}
      });
    }

    it("fork stale-before-start seals exact absence, not a message ACK", async () => {
      const r = await actualMainLaunchControl(host, width, false, "stale");
      try {
        await expect(r.pending).rejects.toThrow("changed generation");
        expect(r.createWorker).not.toHaveBeenCalled();
        expect(r.generation.workerQuiescence.settled).toBe(false);
        expect(r.generation.workerAbsence?.proven).toBe(true);
        expect(r.generation.worker.start()).toBe(false); expect(r.createWorker).not.toHaveBeenCalled();
      } finally {await r.cleanup();}
    });

    for (const vfork of [false, true]) it(`${vfork ? "vfork" : "fork"} deferred cancellation seals main absence before retiring its lease`, async () => {
      const r = await actualMainLaunchControl(host, width, vfork, "deferred");
      try {
        await r.preflight; r.cancel();
        if (vfork) await r.pending; else await expect(r.pending).rejects.toThrow("cancelled");
        expect(r.createWorker).not.toHaveBeenCalled();
        expect(r.generation.workerAbsence?.proven).toBe(true);
        expect(r.generation.workerQuiescence.settled).toBe(false);
        expect(r.generation.execRetirement.settled).toBe(false);
        expect(r.events.at(-1)).toMatchObject({kind: "retired", mainAbsent: true, mainFence: "missing", leaseDisposition: "quiescent"});
        expect(r.generation.worker.start()).toBe(false);
      } finally {await r.cleanup();}
    });

    it("attempted main without an ACK stays forced after native termination", async () => {
      const r = await actualMainLaunchControl(host, width, false, "started");
      try {
        await r.pending; await r.retire();
        expect(r.createWorker).toHaveBeenCalledOnce();
        expect(r.generation.workerAbsence?.proven).toBe(false);
        expect(r.generation.workerQuiescence.settled).toBe(false);
        expect(r.events.at(-1)).toMatchObject({kind: "retired", mainAbsent: false, mainFence: "missing", leaseDisposition: "forced"});
      } finally {await r.cleanup();}
    });

    it("an old cancelled main cannot mutate a replacement generation at the same PID", async () => {
      const r = await actualMainLaunchControl(host, width, false, "deferred");
      try {
        await r.preflight;
        const replacement = {memory: new WebAssembly.Memory({initial: 1}), worker: new MockWorkerHandle(),
          workerQuiescence: createWorkerQuiescence(), execRetirement: createWorkerQuiescence()};
        r.processes.set(CHILD, replacement); r.cancel();
        await expect(r.pending).rejects.toThrow("cancelled");
        expect(r.processes.get(CHILD)).toBe(replacement);
        expect(replacement.workerQuiescence.settled).toBe(false);
        expect(replacement.execRetirement.settled).toBe(false);
        expect(r.generation.workerAbsence?.proven).toBe(true);
        expect(r.events.at(-1)).toMatchObject({kind: "retired", registration: "superseded", mainAbsent: true, mainFence: "missing"});
        expect(r.generation.worker.start()).toBe(false); expect(r.createWorker).not.toHaveBeenCalled();
      } finally {await r.cleanup();}
    });

    for (const vfork of [false, true]) it(`${vfork ? "vfork" : "fork"} actual main listener accepts a disposable realm's own terminal ACK`, async () => {
      let realm!: Worker;
      const r = await actualMainLaunchControl(host, width, vfork, "started", () => {
        realm = new Worker(`const {parentPort}=require('node:worker_threads');
          parentPort.on('message',()=>{});
          parentPort.once('message',()=>{parentPort.postMessage({type:'memory_quiescent',pid:${CHILD}});});
          parentPort.postMessage({type:'fork_replay_ready',pid:${CHILD}});`, {eval: true});
        return realm as unknown as WorkerHandle;
      });
      try {
        if (vfork) {await r.preflight; await r.replay.waitUntilReady();} else await r.pending;
        expect(r.generation.workerQuiescence.settled).toBe(false);
        const exit = once(realm, "exit"); realm.postMessage("return from actual realm control");
        await r.generation.workerQuiescence.promise; await r.retire(); await exit; await r.pending;
        expect(r.createWorker).toHaveBeenCalledOnce();
        expect(r.generation.workerQuiescence.settled).toBe(true);
        expect(DeferredWorkerHandle.sealNeverStarted(r.generation.worker)).toBe(false);
        expect(r.events.at(-1)).toMatchObject({kind: "retired", mainFence: "acknowledged", mainAbsent: false, leaseDisposition: "quiescent"});
      } finally {await r.cleanup();}
    });
  });
}

it("an unknown main handle never acquires absence from terminate or a timeout", async () => {
  const handle = new MockWorkerHandle();
  const generation = {worker: handle, workerQuiescence: createWorkerQuiescence(), execRetirement: createWorkerQuiescence()};
  const absent = vi.fn(); prepareProcessWorkerAbsence(generation, absent);
  await handle.terminate();
  expect(sealProcessWorkerAbsence(generation)).toBe(false);
  expect(generation.workerQuiescence.settled).toBe(false);
  expect(generation.execRetirement.settled).toBe(false);
  expect(absent).not.toHaveBeenCalled();
});
