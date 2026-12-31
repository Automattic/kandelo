import type { DirectWorkers } from "../src/direct/direct-workers";
import { threadSlotAt } from "../src/kernel/thread-slots";
import { WasmModuleCache } from "../src/kernel/wasm-module-cache";
import { SharedLibraries } from "../src/kernel/shared-libraries";
import { beforeEach, expect, it, vi } from "vitest";
import { Worker } from "node:worker_threads";
import { once } from "node:events";
import {
  isProcessWorkerStartupCanceled,
} from "../src/program/worker-quiescence";
import { ProcessGenerationObservations, type ProcessGenerationEventData } from "../src/shared/process-generation-observation";
import type { WorkerHandle } from "../src/shared/worker-adapter";
import { grantedMemories } from "./support/granted-memories";
import type { HostDiagnostic } from "../src/shared/host-diagnostic";
import { KernelReentrantEntryError } from "../src/kernel/entry-gate";
import { ProgramDriver } from "../src/kernel/program-driver";
import { ThreadWorkers, type ThreadWorker } from "../src/kernel/thread-workers";
import type {
  KernelDriver,
  ThreadLaunch,
} from "../src/kernel/driver";
import { MockWorkerAdapter, NodeWorkerHandle } from "../src/shared/worker-adapter";
import {
  ABI_VERSION,
  WORKER_LEFT,
} from "../src/generated/abi";
import { decidingKernel } from "./support/program-driver-fixture";
import { kernelSyscallSubmitModules } from "./support/syscall-submit-module";
import { bindPlainProgramFacts } from "./support/program-facts";
import { sharedProgramFacts } from "../src/program/program-facts";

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
  execDuringClone = false,
  /** Whether the program cannot go on when a thread of it may still run. */
  needsProof = false,
) {
  let replaced = false, asked = false;
  const pid = 41, tid = 73;
  const { memories, facts } = grantedMemories();
  const memoryLease = await memories.fresh({ ptrWidth, initialPages: 4, maximumPages: 4 });
  const memory = memoryLease.memory;
  // The kernel handed out slot 1 with the clone.
  const slots = new Set([1]), events: ProcessGenerationEventData[] = [];
  // The mocked Worker never executes the module. Clone admission still
  // compiles a real Wasm module through the same cache as the host entry.
  const programBytes = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0]).buffer;
  const programModule = bindPlainProgramFacts(new WebAssembly.Module(programBytes));
  const info = { memory, memoryLease, programBytes, programModule, ptrWidth, channelOffset: 0,
    libraries: [], secureExec: false,
  };
  const processes = new Map<number, any>([[pid, info]]);
  const observations = new ProcessGenerationObservations(event => events.push(event));
  observations.enable(); observations.admit(pid, info);
  const createWorker = vi.fn((_init: unknown): any => factory?.() ?? new MockWorkerAdapter().createWorker({}));
  const retireChannels = vi.fn(async () => {});
  let observeLaunch!: () => void;
  const launched = new Promise<void>(resolve => { observeLaunch = resolve; });
  let admitted!: ThreadWorker;
  const originalAdmission = observations.threadAdmitted.bind(observations);
  observations.threadAdmitted = (generation, thread) => {
    admitted = thread as ThreadWorker; originalAdmission(generation, thread);
  };
  const cloneDone = vi.fn();
  /** Whether the kernel still does what made the thread. It refuses an entry then. */
  let inTheCallersTurn = false, refusedEntries = 0;
  // The rule is the kernel's (runtime_core::worker_left).
  const workerLeft = vi.fn<KernelDriver["workerLeft"]>(() => WORKER_LEFT.expected);
  const kernelWorker = Object.assign(await decidingKernel(), {
    wasmModules: new WasmModuleCache(),
    // No program in the fixture loads a library.
    sharedLibraries: new SharedLibraries({
      version: async () => 0, read: async () => null, admitTranslation: async () => undefined,
    }, () => { throw new Error("no library is read here"); }),
    isExecHandoffActive: () => replaced,
    cloneDone,
    async giveBackThreadSlot(_pid, id, surely) {
      if (surely) expect(slots.delete(id)).toBe(true);
      return surely || !needsProof;
    },
    syscallSubmitModules: () => syscallSubmit,
    forkResumeStatus: () => forkResumeStatus,
    // Only a JavaScriptCore host has a rewriter.
    retirementChecksModule: () => undefined,
    // Direct syscalls are off in these launches, as on the default backend.
    direct: { attachment: () => undefined, failIfHeldLock: () => false, release() {} } as unknown as DirectWorkers,
    // This fixture has no platform clock transport.
    getWorkerRealtimeClock: () => undefined,
    programState() {
      if (inTheCallersTurn) {
        refusedEntries++;
        throw new KernelReentrantEntryError("state", "the start of a thread");
      }
      if (!asked) {
        asked = true;
        replaced ||= execDuringClone;
        return replaced ? "gone" : "runs";
      }
      // The launch acts on the answer before the next macrotask.
      setTimeout(observeLaunch);
      return disposition === "stale" ? "gone" : disposition === "dead" ? 137 : "runs";
    },
    retireChannels,
    workerLeft,
  } satisfies Pick<KernelDriver,
    "wasmModules" | "sharedLibraries" | "isExecHandoffActive" | "cloneDone" | "giveBackThreadSlot" |
    "getWorkerRealtimeClock" | "syscallSubmitModules" | "forkResumeStatus" | "retirementChecksModule" |
    "direct" |
    "programState" | "retireChannels" | "workerLeft"
  >);
  const intentionallyTerminated = new WeakSet<object>();
  const diagnostics: HostDiagnostic[] = [];
  const endWorker = async (worker: WorkerHandle) => {
    intentionallyTerminated.add(worker);
    await worker.terminate().catch(() => {});
  };
  const { promise: threadIsGone, resolve: threadGone } = Promise.withResolvers<void>();
  const programs: ProgramDriver<any> = new ProgramDriver<any>({
    kernel: () => kernelWorker as never,
    current: pid => processes.get(pid),
    takeThreads: pid => threads.take(pid),
    onEnding() {}, publishExit() {},
    endWorker: async (_pid, _info, thread) => {
      const { termination, worker } = thread as ThreadWorker;
      await (termination ?? endWorker(worker));
      // The kernel hears of it in this turn.
      setTimeout(threadGone);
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
    programs: { failed }, observations,
    reportDiagnostic: diagnostic => { diagnostics.push(diagnostic); },
  });
  const launch = (tid: number, id: number): Promise<void> => {
    inTheCallersTurn = true;
    try {
      return threads.launch({
        pid, caller: pid, tid, fnPtr: 1, argPtr: 0, stackPtr: 0, tlsPtr: 0, ctidPtr: 0, memory, space: memory,
        slot: { id, ...threadSlotAt(0, 4 * 65536, { offset: 0, byteLength: 65536 }) },
      } as ThreadLaunch, (start) => start());
    } finally { inTheCallersTurn = false; }
  };
  const pending = launch(tid, 1);
  return { pending, launch, get refusedEntries() { return refusedEntries; }, launched, info, programModule, programBytes, slots, threads, observations, events, createWorker, retireChannels,
    /** What the kernel heard of the clone. */
    get started() { return cloneDone.mock.calls.map(([thread, started]) => { expect(thread.tid).toBe(tid); return started; }); }, workerLeft, diagnostics, failed,
    get admitted() { return admitted; },
    /** End the process. It has no main Worker here; only its thread counts. */
    async retire(exec = false): Promise<boolean> {
      let exact: boolean;
      if (exec) {
        const left = threads.of(pid).length === 0;
        programs.replaced(pid, info, true);
        if (!left) await threadIsGone;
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

/** Why threads did not start, as the console says it. */
const failures = () => vi.mocked(console.error).mock.calls.map(([message]) => message);
beforeEach(() => { vi.spyOn(console, "error").mockReset().mockImplementation(() => {}); });

for (const host of ["node", "browser"] as const) for (const ptrWidth of [4, 8] as const) {
  it(`${host} actual clone stale-before-launch reclaims a sealed absent realm (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "stale");
    await r.pending;
    expect(failures()).toEqual([expect.stringContaining("changed generation before thread Worker launch")]);
    expect(r.started).toEqual([false]);
    await r.admitted.termination;
    expect(r.createWorker).not.toHaveBeenCalled();
    expect(r.slots.size).toBe(0);
    expect(r.admitted.workerAbsence?.proven).toBe(true);
    expect(r.admitted.workerQuiescence.settled).toBe(false);
    expect(r.threads.all()).toEqual([]);
    expect(r.retireChannels).toHaveBeenCalledExactlyOnceWith(41, r.info.memory, CHANNEL);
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
    expect(r.admitted.worker.start()).toBe(false);
    expect(await r.retire(exec)).toBe(true);
    expect(r.events.at(-1)).toMatchObject({ threads: 1, acknowledgedThreads: 0, absentThreads: 1,
      threadFences: "acknowledged-or-absent", leaseDisposition: "quiescent" });
  });

  it(`${host} actual clone whose Worker the engine refused gives back its slot (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "constructor-failure",
      () => { throw Error("no room for a Worker"); });
    await r.pending;
    expect(failures()).toEqual([expect.stringContaining("no room for a Worker")]);
    expect(r.started).toEqual([false]);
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

  it.each([
    ["before it runs", ""], ["later", "parentPort.postMessage({type:'thread_ready',pid:41,tid:73});"],
  ])(`${host} actual clone detects a Worker that exits unexpectedly (${ptrWidth}): %s`, async (_when, first) => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started", () => new NodeWorkerHandle(new Worker(
      `const {parentPort}=require('node:worker_threads');${first}parentPort.once('message',()=>process.exit(70));`, { eval: true })));
    r.workerLeft.mockReturnValue(first ? WORKER_LEFT.failed : WORKER_LEFT.didNotStart);
    await r.launched;
    if (first) await r.pending;
    r.admitted.worker.postMessage("end");
    await r.pending;
    expect(r.started).toEqual([first !== ""]);
    await vi.waitFor(() => expect(r.admitted.termination).toBeDefined());
    await r.admitted.termination;
    expect(r.workerLeft).toHaveBeenCalledExactlyOnceWith(41, r.info.memory, 73, "workerLost");
    expect(r.diagnostics).toEqual([expect.objectContaining({ message: expect.stringContaining("exit code 70") })]);
    expect(r.failed.mock.calls.map(([pid, , cause]) => [pid, cause])).toEqual(first ? [[41, "workerLost"]] : []);
    // Nothing is left of the thread, for its Worker is known to have ended.
    if (host === "node") expect(r.slots.size).toBe(0);
  });

  it(`${host} actual clone sends what the kernel worker read of the program, so its Worker need not read it (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    expect((r.createWorker.mock.calls[0]![0] as { programFacts: unknown }).programFacts).toBe(sharedProgramFacts(r.programModule));
    r.createWorker.mock.results[0].value.simulateMessage({ type: "thread_ready", pid: 41, tid: 73 });
    await r.pending;
    r.createWorker.mock.results[0].value.simulateMessage({ type: "memory_quiescent", pid: 41, tid: 73 });
    await r.admitted.termination;
    await r.retire();
  });

  it(`${host} actual clone of a later thread asks the kernel only when it may answer (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    const { simulateMessage } = r.createWorker.mock.results[0].value;
    simulateMessage.call(r.createWorker.mock.results[0].value, { type: "thread_ready", pid: 41, tid: 73 });
    await r.pending;
    // The program's module for threads is there now, so nothing has to be waited for.
    void r.launch(74, 2);
    await vi.waitFor(() => expect(r.createWorker).toHaveBeenCalledTimes(2));
    expect(r.refusedEntries).toBe(0);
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
    expect(r.events.at(-1)).toMatchObject({ threads: 1, acknowledgedThreads: 0, absentThreads: 0,
      threadFences: "missing", leaseDisposition: host === "node" ? "quiescent" : "forced" });
  });

  it(`${host} actual clone gives an exec's new program no thread (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started", undefined, true);
    await r.pending;
    expect(failures()).toEqual([expect.stringContaining("Process 41 changed generation during clone")]);
    // The kernel takes the thread back, and then its slot.
    expect(r.started).toEqual([false]);
    expect(r.slots.size).toBe(0);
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
    r.workerLeft.mockReturnValue(WORKER_LEFT.failed);
    // Its Worker leaves without the message that proves it stopped.
    backing.simulateError(Error("the engine lost it"));
    await vi.waitFor(() => expect(r.admitted.termination).toBeDefined());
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
  ] as const)(`${host} actual clone ends a program whose thread fails (${ptrWidth}): %s`, async (text, cause, status, note) => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    const backing = r.createWorker.mock.results[0].value;
    backing.simulateMessage({ type: "thread_ready", pid: 41, tid: 73 });
    await r.pending;
    r.workerLeft.mockReturnValue(WORKER_LEFT.failed);
    backing.simulateMessage({ type: "memory_quiescent", pid: 41, tid: 73, failure: { message: text, cause } });
    await vi.waitFor(() => expect(r.failed).toHaveBeenCalled());
    expect(r.workerLeft).toHaveBeenCalledExactlyOnceWith(41, r.info.memory, 73, cause);
    expect(r.diagnostics).toEqual([expect.objectContaining({
      pid: 41, status, source: "thread worker failure", message: expect.stringContaining(note),
    })]);
    expect(r.failed).toHaveBeenCalledExactlyOnceWith(41, r.info, cause, status, undefined, "signal");
    await r.admitted.termination;
    expect(r.slots.size).toBe(0);
    await r.retire();
  });

  it(`${host} actual clone fails when its Worker does before the thread runs (${ptrWidth})`, async () => {
    const r = await actualCloneRetirementControl(host, ptrWidth, "started");
    await r.launched;
    const backing = r.createWorker.mock.results[0].value;
    r.workerLeft.mockReturnValue(WORKER_LEFT.didNotStart);
    backing.simulateMessage({ type: "memory_quiescent", pid: 41, tid: 73,
      failure: { message: "no table export\n    at worker", cause: "workerLost" } });
    await r.pending;
    expect(failures()).toEqual([expect.stringContaining("the thread did not start: no table export")]);
    expect(r.started).toEqual([false]);
    expect(r.workerLeft).toHaveBeenCalledExactlyOnceWith(41, r.info.memory, 73, "workerLost");
    // The program goes on without the thread it did not get.
    expect(r.failed).not.toHaveBeenCalled();
    expect(r.diagnostics).toEqual([expect.objectContaining({ pid: 41, status: undefined })]);
    await r.admitted.termination;
    expect(r.slots.size).toBe(0);
    await r.retire();
  });
}
