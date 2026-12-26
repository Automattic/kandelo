// KgpuHost's worker lifecycle against a scripted worker handle and kernel
// port, with no kernel or GPU worker: the orderings the end-to-end cases in
// kgpu-host.test.ts can only observe indirectly. Ruling R15 is the main one:
// the kernel device is reset only after the failed worker is proven gone,
// since a worker that may still run could write frames the reset releases.
import { describe, expect, it, vi } from "vitest";
import { KGPU_RESTART_AWAITS_BACKING, KgpuHost, type GpuDeviceState, type KgpuKernelPort } from "../src/kgpu/kgpu-host";
import { MockWorkerHandle } from "../src/worker-adapter";
import { KernelReentrantEntryError } from "../src/kernel-entry-gate";
import { ByteRing } from "../src/device-worker/ring";
import {
  KGPU_ACCESS_READ, KGPU_ACCESS_WRITE, KGPU_BUFFER_HEADER_SIZE, KGPU_COMPLETION_CONTEXT_LOST, KGPU_COMPLETION_RETIRED,
  KGPU_COMPLETION_SIZE, KGPU_EXTENT_SIZE, KGPU_RECORD_FIELDS, KGPU_SUBMISSION_HEADER_SIZE, KGPU_SUBMISSION_SUBMIT,
} from "../src/generated/abi";
import { KGPU_READBACK, type GpuWorkerInit } from "../src/kgpu/protocol";
import { createWebgl2Backend } from "../src/kgpu/webgl2-backend";
import {
  createWebGL2Context, type DoubleBuffer, type DoubleProgram, type DoubleRenderbuffer, type DoubleTexture,
  type DoubleVertexArray,
} from "./support/kgpu-webgl2-double";
import {
  EEXIST, EINVAL, EIO, ENOENT, ENOMEM, EPROTO, INITIAL_DRAW_STATE, decodeDrawState, encodeDrawState,
} from "../src/kgpu/backend";

const SCISSOR_TEST = 0x0c11, RGBA8 = 0x8058, DEPTH_COMPONENT24 = 0x81a6, DEPTH24_STENCIL8 = 0x88f0;

/** A worker whose termination completes only when the test says so. */
class HeldWorker extends MockWorkerHandle {
  terminations = 0;
  #gone: (() => void) | null = null;
  terminate(): Promise<number> {
    this.terminations++;
    return new Promise<number>(resolve => { this.#gone = () => resolve(1); });
  }
  gone(): void { this.#gone?.(); }
}

function backing(): WebAssembly.Memory {
  return new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
}

/** Let scheduled pumps and promise continuations run. */
const settle = async () => {
  for (let i = 0; i < 5; i++) await new Promise(resolve => setTimeout(resolve, 0));
};

/** A worker whose termination completes at once while the fake shell
 * driving its rings and port keeps running: a browser worker that outlives
 * `Worker.terminate()` (R21/R22). */
class ZombieWorker extends MockWorkerHandle {
  terminations = 0;
  terminate(): Promise<number> {
    this.terminations++;
    return Promise.resolve(1);
  }
}

const F = KGPU_RECORD_FIELDS;

/** A submit record of `context`/`seqno` whose buffer table holds one entry
 * per `entries` item: an access and its [offset, len] extents. */
function submitRecord(context: number, seqno: bigint, entries: [number, [number, number][]][]): Uint8Array {
  const size = KGPU_SUBMISSION_HEADER_SIZE + entries.reduce((n, [, e]) => n + KGPU_BUFFER_HEADER_SIZE + e.length * KGPU_EXTENT_SIZE, 0);
  const record = new Uint8Array(size), view = new DataView(record.buffer);
  view.setUint32(F.submission.kind, KGPU_SUBMISSION_SUBMIT, true);
  view.setUint32(F.submission.context, context, true);
  view.setBigUint64(F.submission.seqno, seqno, true);
  view.setUint32(F.submission.bufferCount, entries.length, true);
  let at = KGPU_SUBMISSION_HEADER_SIZE;
  for (const [access, extents] of entries) {
    view.setUint32(at + F.buffer.access, access, true);
    view.setUint32(at + F.buffer.extentCount, extents.length, true);
    at += KGPU_BUFFER_HEADER_SIZE;
    for (const [offset, len] of extents) {
      view.setBigUint64(at + F.extent.offset, BigInt(offset), true);
      view.setUint32(at + F.extent.len, len, true);
      at += KGPU_EXTENT_SIZE;
    }
  }
  return record;
}

/** The GPU worker's side of a session, scripted: it pushes completions on
 * the completion ring and posts readbacks on the session port, as
 * `gpu-worker.ts` does. */
function fakeShell(worker: MockWorkerHandle) {
  const init = worker.sentMessages[0] as GpuWorkerInit;
  const completions = new ByteRing(init.completions);
  /** Readbacks posted, as the shell counts them (`ordinal`). */
  let posted = 0;
  return {
    complete(kind: number, context: number, seqno: bigint, aux: number) {
      const record = new Uint8Array(KGPU_COMPLETION_SIZE), view = new DataView(record.buffer);
      view.setUint32(F.completion.kind, kind, true);
      view.setUint32(F.completion.context, context, true);
      view.setBigUint64(F.completion.seqno, seqno, true);
      view.setUint32(F.completion.aux, aux, true);
      expect(completions.push(record)).toBe(true);
      init.port.postMessage(null);
    },
    readback(context: number, seqno: bigint, buffer: number, offset: number, bytes: Uint8Array, ordinal = posted) {
      posted = ordinal + 1;
      init.port.postMessage({ type: KGPU_READBACK, context, seqno, buffer, offset, bytes, ordinal }, [bytes.buffer]);
    },
    /** The session port the host listens on, as a zombie that kept it. */
    port: init.port,
  };
}

function harness(memory: () => WebAssembly.Memory | null = (() => { const m = backing(); return () => m; })(),
  { drained = [] as Uint8Array[], zombie = false, resetDelay = -1, resetAnswers = [] as number[],
    watchdogAnswers = [] as number[] } = {}) {
  const calls: string[] = [];
  const workers: MockWorkerHandle[] = [];
  const diagnostics: string[] = [];
  /** The device states the host reported (`onDeviceState`). */
  const states: GpuDeviceState[] = [];
  /** Each completion batch the kernel received, with a copy of the group
   * backing taken when it arrived. */
  const completed: { bytes: Uint8Array; group: Uint8Array }[] = [];
  const kernel: KgpuKernelPort = {
    drain: () => { calls.push("drain"); return drained.shift() ?? new Uint8Array(0); },
    complete: records => {
      calls.push("complete");
      completed.push({ bytes: records.slice(), group: new Uint8Array(memory()!.buffer).slice() });
      return 0;
    },
    // The kernel's restart decision (ruling G6); -1 keeps the device down,
    // so these cases see one session each unless they ask for a restart.
    // `resetAnswers` scripts successive resets; `resetDelay` answers the rest.
    reset: () => { calls.push("reset"); return resetAnswers.shift() ?? resetDelay; },
    setRenderer: available => { calls.push(`renderer ${available}`); },
    executorReady: () => { calls.push("executor ready"); },
    // Idle unless a case scripts the kernel's hang watchdog.
    watchdog: () => { calls.push("watchdog"); return watchdogAnswers.shift() ?? -1; },
  };
  const host = new KgpuHost({
    renderer: "webgl2",
    executor: { executorBytes: new ArrayBuffer(8) },
    createWorker: () => { const worker = zombie ? new ZombieWorker() : new HeldWorker(); workers.push(worker); return worker; },
    groupMemory: memory,
    kernel,
    onDiagnostic: message => diagnostics.push(message),
    onDeviceState: state => states.push(state),
  });
  return { host, calls, workers: workers as HeldWorker[], diagnostics, completed, kernel, states };
}


/** A WebGL refusal the backend no longer asks about (ruling G4): the call
 * answers 0, and exactly one GL error flag is left for the executor's run
 * check, which reads it through `getError`. */
function expectPendingRefusal(backend: { getError(): number }, result: number): void {
  expect(result).toBe(0);
  expect(backend.getError()).not.toBe(0);
  expect(backend.getError()).toBe(0);
}

describe("KgpuHost lifecycle", () => {
  it("starts no worker before the first kick, then exactly one", async () => {
    const { host, workers } = harness();
    await settle();
    expect(workers).toHaveLength(0);
    host.onKick();
    host.onKick();
    await settle();
    expect(workers).toHaveLength(1);
    expect(host.status().state).toBe("running");
  });

  it("falls silent with a GPU worker that has nothing to do", async () => {
    // Each side used to ring the other after every pass, sent or not, so
    // an idle GL program kept two workers busy: thousands of messages a
    // second in every browser, and gigabytes of garbage in WebKit.
    const record = submitRecord(1, 1n, []);
    const { host, workers } = harness(undefined, { drained: [record] });
    host.onKick();
    await settle();
    // The worker's side, as `gpu-worker.ts` ends each pass.
    const init = workers[0]!.sentMessages[0] as GpuWorkerInit;
    const submissions = new ByteRing(init.submissions), completions = new ByteRing(init.completions);
    const taken = new Uint8Array(64 * 1024);
    let doorbells = 0, records = 0;
    const pass = () => {
      do { while (submissions.pop(taken) > 0) records++; } while (!submissions.idle());
      if (completions.wakeConsumer()) init.port.postMessage(null);
    };
    init.port.onmessage = () => { doorbells++; pass(); };
    pass();
    for (let i = 0; i < 20; i++) await settle();
    expect(records).toBe(1);
    // At most the one that announced the record.
    expect(doorbells).toBeLessThanOrEqual(1);
    const ended = host.terminate();
    workers[0]!.gone();
    await ended;
  });

  it("resets the device only after a failed worker is proven gone (R15)", async () => {
    const { host, calls, workers } = harness();
    host.onKick();
    await settle();
    workers[0]!.simulateError(new Error("renderer crashed"));
    await settle();
    // Termination was asked for but has not completed: the worker might
    // still be running, so the kernel must not have released anything.
    expect(workers[0]!.terminations).toBe(1);
    expect(calls).not.toContain("reset");
    expect(host.status().state).toBe("resetting");
    workers[0]!.gone();
    await settle();
    expect(calls.filter(call => call === "reset")).toHaveLength(1);
    // The kernel kept the device down (-1): no restart, and the renderer
    // is not set again.
    expect(calls).not.toContain("renderer true");
    expect(host.status()).toMatchObject({ state: "down", resets: 1, workersStarted: 1 });
    host.onKick();
    await settle();
    expect(workers).toHaveLength(1);
  });

  it("a_hung_device_is_reset_through_the_ordinary_path (F17)", async () => {
    // The kernel's watchdog answers "ask again in 5 ms", then "hung": the
    // host fails the session, terminates the worker and resets the
    // device, as for any failed worker.
    const { host, calls, workers, diagnostics } = harness(undefined, {
      drained: [submitRecord(1, 5n, [[KGPU_ACCESS_WRITE, [[0x100, 8]]]])], watchdogAnswers: [5, 0],
    });
    host.onKick();
    await settle();
    for (let i = 0; i < 20 && calls.filter(c => c === "watchdog").length < 2; i++) await new Promise(r => setTimeout(r, 5));
    workers[0]!.gone();
    await settle();
    expect(calls.filter(call => call === "watchdog")).toHaveLength(2);
    expect(calls.filter(call => call === "reset")).toHaveLength(1);
    expect(workers[0]!.terminations).toBe(1);
    expect(diagnostics).toContain("kgpu: GPU hang: the oldest forwarded submission made no progress (see the kernel log)");
  });

  it("acts on a hang even when its own pump re-armed the watchdog (Task 7 review I2)", async () => {
    // The watchdog's pre-pump drains a new submission, which arms the
    // timer again, and then the kernel answers "hung". A hang is reported
    // once per reset, so the re-armed timer would only meet -1: the host
    // must fail the session now.
    const { host, calls, workers, diagnostics } = harness(undefined, {
      drained: [submitRecord(1, 5n, [[KGPU_ACCESS_WRITE, [[0x100, 8]]]]), new Uint8Array(0),
        submitRecord(1, 6n, [[KGPU_ACCESS_WRITE, [[0x200, 8]]]])],
      watchdogAnswers: [0],
    });
    host.onKick();
    await settle();
    for (let i = 0; i < 20 && !calls.includes("watchdog"); i++) await new Promise(r => setTimeout(r, 5));
    // The second submission was drained by the watchdog's own pump.
    expect(calls.filter(call => call === "drain").length).toBeGreaterThanOrEqual(3);
    await settle();
    expect(diagnostics).toContain("kgpu: GPU hang: the oldest forwarded submission made no progress (see the kernel log)");
    expect(workers[0]!.terminations).toBe(1);
    workers[0]!.gone();
    await settle();
    expect(calls.filter(call => call === "reset")).toHaveLength(1);
    expect(calls.filter(call => call === "watchdog")).toHaveLength(1);
  });

  it("pumps completions before asking the watchdog (Task 6 review I1)", async () => {
    // A retirement the GPU worker wrote while this thread was stalled sits
    // in the ring with no doorbell. The kernel must have it before it
    // judges a hang, or a host stall would look like one.
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const watchdogDelay = 5;
    const { host, calls, workers } = harness(undefined, {
      drained: [submitRecord(1, 5n, [[KGPU_ACCESS_WRITE, [[0x100, 8]]]])], watchdogAnswers: [watchdogDelay, -1],
    });
    try {
      host.onKick();
      // Run the immediate pump and first watchdog without reaching the retry.
      await vi.advanceTimersByTimeAsync(1);
      expect(calls.filter(call => call === "watchdog")).toHaveLength(1);

      const init = workers[0]!.sentMessages[0] as GpuWorkerInit;
      const record = new Uint8Array(KGPU_COMPLETION_SIZE), view = new DataView(record.buffer);
      view.setUint32(F.completion.kind, KGPU_COMPLETION_RETIRED, true);
      view.setUint32(F.completion.context, 1, true);
      view.setBigUint64(F.completion.seqno, 5n, true);
      expect(new ByteRing(init.completions).push(record)).toBe(true);

      const asked = calls.length;
      await vi.advanceTimersByTimeAsync(watchdogDelay);
      const after = calls.slice(asked);
      expect(after).toContain("watchdog");
      expect(after.indexOf("complete")).toBeGreaterThanOrEqual(0);
      expect(after.indexOf("complete")).toBeLessThan(after.indexOf("watchdog"));
    } finally {
      const terminated = host.terminate();
      workers[0]?.gone();
      vi.useRealTimers();
      await terminated;
    }
  });

  it("resets once for a worker that errors and then exits", async () => {
    const { host, calls, workers } = harness();
    host.onKick();
    await settle();
    workers[0]!.simulateError(new Error("trap"));
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await settle();
    expect(calls.filter(call => call === "reset")).toHaveLength(1);
    expect(workers[0]!.terminations).toBe(1);
  });

  it("restarts_after_the_kernel_delay (G6)", async () => {
    // The kernel answers the reset with a delay; the host obeys it with a
    // new worker, and sets the renderer only once that one is ready.
    const { host, calls, workers, diagnostics } = harness(undefined, { resetDelay: 20 });
    host.onKick();
    await settle();
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await settle();
    expect(host.status()).toMatchObject({ state: "down", resets: 1, workersStarted: 1 });
    await new Promise(resolve => setTimeout(resolve, 40));
    await settle();
    expect(workers).toHaveLength(2);
    expect(calls).not.toContain("renderer true");
    workers[1]!.simulateMessage({ type: "kandelo.kgpu.worker-ready.v1" });
    await settle();
    expect(calls.at(-1)).toBe("renderer true");
    expect(host.status()).toMatchObject({ state: "running", workersStarted: 2, resets: 1 });
    expect(diagnostics.some(d => /stays down/.test(d))).toBe(false);
  });

  it("restart_watch_stops_once_the_restart_serves (Task 3 review M1)", async () => {
    // The restart watch asks the kernel while a restart is outstanding. An
    // answer still in flight when the restarted worker serves must not
    // re-arm it: once the device is up, a positive answer is the hang
    // watchdog's "ms until due", which that watchdog owns.
    const { host, calls, workers, kernel } = harness(undefined, { resetDelay: 20 });
    let answer: ((ms: number) => void) | null = null;
    const watchdogs = () => calls.filter(call => call === "watchdog").length;
    kernel.watchdog = () => {
      calls.push("watchdog");
      return new Promise<number>(resolve => { answer = resolve; }) as unknown as number;
    };
    host.onKick();
    await settle();
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await settle();
    expect(watchdogs()).toBe(1);
    await new Promise(resolve => setTimeout(resolve, 40));
    workers[1]!.simulateMessage({ type: "kandelo.kgpu.worker-ready.v1" });
    await settle();
    expect(host.status()).toMatchObject({ state: "running", workersStarted: 2 });
    answer!(5);
    await new Promise(resolve => setTimeout(resolve, 30));
    await settle();
    expect(watchdogs()).toBe(1);
  });

  it("stays_down_when_the_kernel_says_so (G6)", async () => {
    const { host, calls, workers, diagnostics } = harness(undefined, { resetDelay: -1 });
    host.onKick();
    await settle();
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await new Promise(resolve => setTimeout(resolve, 40));
    await settle();
    expect(workers).toHaveLength(1);
    expect(diagnostics.some(d => /stays down/.test(d))).toBe(true);
    // The embedder's restart still works (BrowserKernel.restartGpu).
    const restarted = host.restart();
    await settle();
    workers[1]!.simulateMessage({ type: "kandelo.kgpu.worker-ready.v1" });
    await restarted;
    expect(calls.at(-1)).toBe("renderer true");
  });

  it("reports_the_device_state_the_kernel_decided (slice 6 H9)", async () => {
    // A reset the kernel answers with a delay is "restarting" with that
    // delay, then "up" once the new worker serves; one it answers -1 is
    // "down", until the embedder's restart brings it "up". Nothing before
    // the first reset.
    const delays = [20, -1];
    const { host, workers, states, kernel } = harness();
    kernel.reset = () => delays.shift() ?? -1;
    host.onKick();
    await settle();
    expect(states).toEqual([]);
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await settle();
    expect(states).toEqual([{ state: "restarting", resets: 1, delayMs: 20 }]);
    await new Promise(resolve => setTimeout(resolve, 40));
    workers[1]!.simulateMessage({ type: "kandelo.kgpu.worker-ready.v1" });
    await settle();
    expect(states.at(-1)).toEqual({ state: "up", resets: 1 });
    workers[1]!.simulateExit(1);
    workers[1]!.gone();
    await settle();
    expect(states.at(-1)).toEqual({ state: "down", resets: 2 });
    const restarted = host.restart();
    await settle();
    workers[2]!.simulateMessage({ type: "kandelo.kgpu.worker-ready.v1" });
    await restarted;
    expect(states).toEqual([
      { state: "restarting", resets: 1, delayMs: 20 }, { state: "up", resets: 1 },
      { state: "down", resets: 2 }, { state: "up", resets: 2 },
    ]);
  });

  it("reset_entry_throw_is_reported_as_such (Task 5 review m3)", async () => {
    // A kernel reset entry that throws decided no restart: the device is
    // down with the error, the reset is not counted, and the restart-limit
    // diagnostic is not said.
    const { host, workers, states, kernel, diagnostics } = harness();
    kernel.reset = () => { throw new Error("kernel trapped"); };
    host.onKick();
    await settle();
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await settle();
    expect(states).toEqual([{ state: "down", resets: 0, resetFailed: "Error: kernel trapped" }]);
    expect(diagnostics.some(d => /restart limit/.test(d))).toBe(false);
    expect(diagnostics.some(d => /reset failed: Error: kernel trapped/.test(d))).toBe(true);
    expect(host.status()).toMatchObject({ state: "down", resets: 0 });
  });

  it("a_retried_set_renderer_skips_a_failed_session (Task 4 review M2)", async () => {
    // The kernel is busy when the restarted worker is ready, so
    // setRenderer is retried on a later turn; by then that worker has
    // failed too. Setting the renderer would claim a worker that is gone.
    const { host, calls, workers, kernel } = harness();
    host.onKick();
    await settle();
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await settle();
    const setRenderer = kernel.setRenderer;
    let busy = true;
    kernel.setRenderer = available => {
      if (busy) {
        busy = false;
        // The new worker dies while the entry waits for its retry.
        workers[1]!.simulateExit(1);
        throw new KernelReentrantEntryError("kgpu set renderer");
      }
      setRenderer(available);
    };
    const restarted = host.restart();
    await settle();
    workers[1]!.simulateMessage({ type: "kandelo.kgpu.worker-ready.v1" });
    await restarted;
    await settle();
    expect(busy).toBe(false);
    expect(calls).not.toContain("renderer true");
    workers[1]!.gone();
    await settle();
    expect(host.status()).toMatchObject({ state: "down", resets: 2, workersStarted: 2 });
  });

  it("terminate_cancels_a_scheduled_restart (G6)", async () => {
    const { host, workers } = harness(undefined, { resetDelay: 20 });
    host.onKick();
    await settle();
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await settle();
    await host.terminate();
    await new Promise(resolve => setTimeout(resolve, 40));
    await settle();
    expect(workers).toHaveLength(1);
  });

  it("sets the renderer again only once a restarted worker is ready", async () => {
    const { host, calls, workers } = harness();
    host.onKick();
    await settle();
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await settle();
    const restarted = host.restart();
    await settle();
    expect(workers).toHaveLength(2);
    expect(calls).not.toContain("renderer true");
    workers[1]!.simulateMessage({ type: "kandelo.kgpu.worker-ready.v1" });
    await restarted;
    expect(calls.at(-1)).toBe("renderer true");
    expect(host.status()).toMatchObject({ state: "running", workersStarted: 2, resets: 1 });
  });

  it("never resets the device at kernel teardown", async () => {
    const { host, calls, workers } = harness();
    host.onKick();
    await settle();
    const closing = host.terminate();
    workers[0]!.gone();
    await closing;
    workers[0]!.simulateExit(1);
    await settle();
    expect(calls).not.toContain("reset");
    expect(host.status().state).toBe("closed");
  });

  it("fails the worker, without draining, once the group backing it addresses is replaced", async () => {
    // Records name offsets into the backing the kernel uses now; a worker
    // holding the old backing would read and write the wrong memory.
    let current = backing();
    const { host, calls, workers, diagnostics } = harness(() => current);
    host.onKick();
    await settle();
    expect(calls).toContain("drain");
    calls.length = 0;
    current = backing();
    host.onKick();
    await settle();
    expect(calls).not.toContain("drain");
    expect(workers[0]!.terminations).toBe(1);
    expect(diagnostics.join("\n")).toMatch(/backing/);
    workers[0]!.gone();
    await settle();
    expect(calls).toEqual(["reset"]);
  });

  // The worker addresses the backing of the one memory group the kernel
  // created with the GPU attribute. The kernel worker tells this host when
  // that backing is dropped (`backingEnded`) and when the kernel creates
  // the next one (`backingStarted`).
  const READY = { type: "kandelo.kgpu.worker-ready.v1" };

  it("parks when the group it serves ends, and starts a worker for the next one", async () => {
    let current: WebAssembly.Memory | null = backing();
    const { host, calls, workers, diagnostics, states } = harness(() => current, { resetDelay: KGPU_RESTART_AWAITS_BACKING });
    host.onKick();
    await settle();
    expect(host.status()).toMatchObject({ state: "running", workersStarted: 1 });

    current = null;
    host.backingEnded();
    await settle();
    // The worker is proven gone before the kernel is told (R15).
    expect(workers[0]!.terminations).toBe(1);
    expect(calls).not.toContain("reset");
    workers[0]!.gone();
    await settle();
    expect(calls).toContain("reset");
    // Not a fault: no reset is counted and nothing is reported.
    expect(host.status()).toMatchObject({ state: "parked", resets: 0, workersStarted: 1 });
    // No record can start a worker while no group has the GPU.
    host.onKick();
    await settle();
    expect(workers).toHaveLength(1);

    const next = backing();
    current = next;
    host.backingStarted();
    await settle();
    expect(workers).toHaveLength(2);
    expect((workers[1]!.sentMessages[0] as GpuWorkerInit).groupMemory).toBe(next);
    expect(calls).not.toContain("renderer true");
    workers[1]!.simulateMessage(READY);
    await settle();
    expect(calls).toContain("renderer true");
    expect(host.status()).toMatchObject({ state: "running", resets: 0, workersStarted: 2 });
    expect({ states, diagnostics }).toEqual({ states: [], diagnostics: [] });
  });

  it("hands the device to a group whose backing appeared while the old worker was stopping", async () => {
    let current = backing();
    // The kernel answers the old worker's end with "start the next one now".
    const { host, calls, workers, diagnostics, states } = harness(() => current, { resetDelay: 0 });
    host.onKick();
    await settle();
    const next = backing();
    current = next;
    host.backingEnded();
    host.backingStarted();
    await settle();
    // Nothing starts on the new backing until the old worker is gone.
    expect(workers).toHaveLength(1);
    expect(calls).not.toContain("reset");
    workers[0]!.gone();
    await settle();
    await settle();
    expect(workers).toHaveLength(2);
    expect((workers[1]!.sentMessages[0] as GpuWorkerInit).groupMemory).toBe(next);
    workers[1]!.simulateMessage(READY);
    await settle();
    expect(host.status()).toMatchObject({ state: "running", resets: 0, workersStarted: 2 });
    expect({ states, diagnostics }).toEqual({ states: [], diagnostics: [] });
  });

  it("forwards records that were queued while no worker ran", async () => {
    // The kernel kicks once, when its outbox turns non-empty. A kick that
    // comes while the device waits for a group starts nothing, and none
    // follows it, so the next worker's start must look for the records.
    let current: WebAssembly.Memory | null = backing();
    const drained: Uint8Array[] = [];
    const { host, workers } = harness(() => current, { resetDelay: KGPU_RESTART_AWAITS_BACKING, drained });
    host.onKick();
    await settle();
    current = null;
    host.backingEnded();
    workers[0]!.gone();
    await settle();
    expect(host.status().state).toBe("parked");
    const record = submitRecord(1, 1n, []);
    drained.push(record);
    host.onKick();
    await settle();
    current = backing();
    host.backingStarted();
    await settle();
    expect(workers).toHaveLength(2);
    const init = workers[1]!.sentMessages[0] as GpuWorkerInit;
    expect(new ByteRing(init.submissions).pop(new Uint8Array(64 * 1024))).toBe(record.byteLength);
  });

  it("a device that never ran a worker waits for the next group too", async () => {
    // The first GPU group ended without drawing. The kernel holds a restart
    // for the next one, so a context create waits and no record arrives to
    // start the worker: the next backing starts it.
    let current: WebAssembly.Memory | null = backing();
    const { host, calls, workers, states } = harness(() => current);
    current = null;
    host.backingEnded();
    await settle();
    expect(host.status()).toMatchObject({ state: "parked", workersStarted: 0, resets: 0 });
    expect(calls).not.toContain("reset");
    current = backing();
    host.backingStarted();
    await settle();
    expect(workers).toHaveLength(1);
    workers[0]!.simulateMessage(READY);
    await settle();
    expect(calls).toContain("renderer true");
    expect(host.status()).toMatchObject({ state: "running", workersStarted: 1, resets: 0 });
    expect(states).toEqual([]);
  });

  it("says nothing when a group ends before its worker is ready", async () => {
    // A program that exits within milliseconds. Its worker's exit used to
    // be reported as a failed restart.
    let current: WebAssembly.Memory | null = null;
    const { host, workers, diagnostics, states } = harness(() => current, { resetDelay: KGPU_RESTART_AWAITS_BACKING });
    host.backingEnded();
    current = backing();
    host.backingStarted();
    await settle();
    expect(workers).toHaveLength(1);
    // An embedder's restart that waits for this worker ends with it.
    const restarted = host.restart();
    current = null;
    host.backingEnded();
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await settle();
    await expect(restarted).resolves.toBeUndefined();
    expect(host.status()).toMatchObject({ state: "parked", resets: 0, workersStarted: 1 });
    expect({ states, diagnostics }).toEqual({ states: [], diagnostics: [] });
    // A worker that fails by itself is still reported.
    current = backing();
    host.backingStarted();
    await settle();
    workers[1]!.simulateExit(1);
    workers[1]!.gone();
    await settle();
    expect(diagnostics.join("\n")).toContain("kgpu restart failed: Error: GPU worker exited with 1");
  });

  it("ends a reported fault when the group ends before the restart", async () => {
    // A worker fails and its group ends before the restart. The embedder
    // was told of the fault, so it is told that it is over; the next
    // group's worker starts without another report.
    let current: WebAssembly.Memory | null = backing();
    const { host, workers, states } = harness(() => current, { resetAnswers: [20], resetDelay: KGPU_RESTART_AWAITS_BACKING });
    host.onKick();
    await settle();
    workers[0]!.simulateExit(1);
    workers[0]!.gone();
    await settle();
    expect(states).toEqual([{ state: "restarting", resets: 1, delayMs: 20 }]);
    current = null;
    host.backingEnded();
    // Nothing is being restarted any more: the fault is over, and the
    // scheduled restart is dropped.
    expect(host.status().state).toBe("parked");
    expect(states.map(state => state.state)).toEqual(["restarting", "up"]);
    await new Promise(resolve => setTimeout(resolve, 40));
    await settle();
    expect(workers).toHaveLength(1);
    current = backing();
    host.backingStarted();
    await settle();
    expect(workers).toHaveLength(2);
    workers[1]!.simulateMessage(READY);
    await settle();
    expect(host.status()).toMatchObject({ state: "running", resets: 1, workersStarted: 2 });
    // The recovery was reported once.
    expect(states.map(state => state.state)).toEqual(["restarting", "up"]);
  });
});

// Ruling G5 (R21/R22): the GPU worker never writes guest memory. Its
// readbacks travel on the session port, and the kernel worker writes them
// at the extents of the record it forwarded before it delivers the
// completion that covers them, counted by the completion's `aux`.
describe("KgpuHost readbacks", () => {
  const memory = backing();
  const group = new Uint8Array(memory.buffer);
  const record = submitRecord(1, 5n, [[KGPU_ACCESS_READ, [[0x300, 4]]], [KGPU_ACCESS_WRITE, [[0x100, 8], [0x200, 8]]]]);
  const pixels = () => Uint8Array.from({ length: 16 }, (_, i) => 0x10 + i);

  it("completion_waits_for_its_readbacks: the kernel sees Retired only after the bytes landed", async () => {
    group.fill(0);
    const { host, workers, completed } = harness(() => memory, { drained: [record] });
    host.onKick();
    await settle();
    const shell = fakeShell(workers[0]!);
    // The ring completion arrives first; its aux says one readback came
    // before it, and none has.
    shell.complete(KGPU_COMPLETION_RETIRED, 1, 5n, 1);
    await settle();
    expect(completed).toHaveLength(0);
    expect(host.status().completions).toBe(0);
    shell.readback(1, 5n, 1, 0, pixels());
    await settle();
    expect(completed).toHaveLength(1);
    // The bytes were written across the entry's two extents, in order,
    // before the kernel saw the completion.
    const seen = completed[0]!.group;
    expect([...seen.subarray(0x100, 0x108), ...seen.subarray(0x200, 0x208)]).toEqual([...pixels()]);
    expect([...seen.subarray(0x108, 0x110)]).toEqual(new Array(8).fill(0));
    expect(host.status()).toMatchObject({ state: "running", completions: 1, resets: 0 });
  });

  it("writes a readback at its offset in the entry", async () => {
    group.fill(0);
    const { host, workers, completed } = harness(() => memory, { drained: [record] });
    host.onKick();
    await settle();
    const shell = fakeShell(workers[0]!);
    shell.readback(1, 5n, 1, 6, Uint8Array.of(1, 2, 3, 4));
    shell.complete(KGPU_COMPLETION_RETIRED, 1, 5n, 1);
    await settle();
    expect(completed).toHaveLength(1);
    expect([...completed[0]!.group.subarray(0x106, 0x108), ...completed[0]!.group.subarray(0x200, 0x202)]).toEqual([1, 2, 3, 4]);
  });

  it("readback_past_buffer_faults_session, as does one for no forwarded submit", async () => {
    for (const [seqno, buffer, offset, length] of [[5n, 1, 0, 17], [5n, 1, 12, 5], [5n, 0, 0, 4], [6n, 1, 0, 4], [5n, 2, 0, 1]] as const) {
      group.fill(0);
      const { host, calls, workers, diagnostics, completed } = harness(() => memory, { drained: [record.slice()] });
      host.onKick();
      await settle();
      const shell = fakeShell(workers[0]!);
      shell.readback(1, seqno, buffer, offset, new Uint8Array(length).fill(0xaa));
      shell.complete(KGPU_COMPLETION_RETIRED, 1, 5n, 1);
      await settle();
      expect(diagnostics.join("\n"), `${seqno} ${buffer} ${offset} ${length}`).toMatch(/readback/);
      expect(workers[0]!.terminations).toBe(1);
      expect(completed).toHaveLength(0);
      expect(group.every(b => b === 0)).toBe(true);
      workers[0]!.gone();
      await settle();
      expect(calls.filter(call => call === "reset")).toHaveLength(1);
    }
  });

  /** A session with one forwarded submit (seqno 5, a 16-byte WRITE
   * entry 1), started and attached to a fake shell. */
  async function started() {
    group.fill(0);
    const h = harness(() => memory, { drained: [record.slice()] });
    h.host.onKick();
    await settle();
    return { ...h, shell: fakeShell(h.workers[0]!) };
  }

  it("readback_ordinals_fault_duplicates_drops_and_reorders (review M1)", async () => {
    // Duplicate: the same readback twice. Drop: ordinal 1 with 0 never
    // posted. Reorder: 1 before 0. Each faults the session, and no
    // completion reaches the kernel early.
    for (const order of [[0, 0], [1], [1, 0]]) {
      const { workers, diagnostics, completed, shell } = await started();
      for (const ordinal of order) shell.readback(1, 5n, 1, 0, Uint8Array.of(0xaa), ordinal);
      shell.complete(KGPU_COMPLETION_RETIRED, 1, 5n, order.length);
      await settle();
      expect(diagnostics.join("\n"), `${order}`).toMatch(/readback \d+ arrived when readback \d+ was due/);
      expect(workers[0]!.terminations).toBe(1);
      expect(completed).toHaveLength(0);
      if (order[0] !== 0) expect(group.every(b => b === 0)).toBe(true);
    }
  });

  it("context_lost_is_held_on_aux (review M5)", async () => {
    const { host, completed, shell } = await started();
    shell.complete(KGPU_COMPLETION_CONTEXT_LOST, 1, 5n, 1);
    await settle();
    expect(completed).toHaveLength(0);
    expect(host.status().completions).toBe(0);
    shell.readback(1, 5n, 1, 0, pixels());
    await settle();
    expect(completed).toHaveLength(1);
    expect([...completed[0]!.group.subarray(0x100, 0x108)]).toEqual([...pixels().subarray(0, 8)]);
  });

  it("late_readback_after_its_completion_faults_and_writes_nothing (review M5)", async () => {
    const { workers, diagnostics, completed, shell } = await started();
    // The completion claims no readback came before it, so it is
    // delivered, and the write map drops the submit it covers.
    shell.complete(KGPU_COMPLETION_RETIRED, 1, 5n, 0);
    await settle();
    expect(completed).toHaveLength(1);
    shell.readback(1, 5n, 1, 0, pixels());
    await settle();
    expect(diagnostics.join("\n")).toMatch(/no forwarded submit 5 of context 1/);
    expect(workers[0]!.terminations).toBe(1);
    expect(group.every(b => b === 0)).toBe(true);
  });

  it("zombie_guard_port_closed_before_terminate (review M5)", async () => {
    // The first guard alone: the host closes its end of the session port
    // before it terminates the worker, so nothing a zombie posts is ever
    // delivered.
    const close = vi.spyOn(MessagePort.prototype, "close");
    try {
      group.fill(0);
      const { host, workers } = harness(() => memory, { drained: [record], zombie: true });
      host.onKick();
      await settle();
      const worker = workers[0]! as unknown as ZombieWorker;
      const terminate = worker.terminate.bind(worker);
      let closedFirst = false;
      worker.terminate = () => { closedFirst = close.mock.contexts.length > 0; return terminate(); };
      worker.simulateError(new Error("renderer crashed"));
      await settle();
      expect(worker.terminations).toBe(1);
      expect(closedFirst).toBe(true);
    } finally {
      close.mockRestore();
    }
  });

  it("zombie_guard_failed_session_is_ignored (review M5)", async () => {
    // The second guard alone: a readback the host's own listener receives
    // after its session failed (one already in flight) writes nothing, and
    // completions pushed afterwards reach no kernel.
    const Channel = globalThis.MessageChannel;
    const made: MessageChannel[] = [];
    globalThis.MessageChannel = class extends Channel { constructor() { super(); made.push(this); } };
    try {
      group.fill(0);
      const { host, calls, workers, completed } = harness(() => memory, { drained: [record], zombie: true });
      host.onKick();
      await settle();
      const shell = fakeShell(workers[0]!);
      workers[0]!.simulateError(new Error("renderer crashed"));
      await settle();
      expect(calls).toContain("reset");
      const listener = made[0]!.port1.onmessage!;
      listener.call(made[0]!.port1, new MessageEvent("message", {
        data: { type: KGPU_READBACK, context: 1, seqno: 5n, buffer: 1, offset: 0, bytes: pixels(), ordinal: 0 },
      }));
      shell.complete(KGPU_COMPLETION_RETIRED, 1, 5n, 1);
      host.onKick();
      await settle();
      expect(group.every(b => b === 0)).toBe(true);
      expect(completed).toHaveLength(0);
    } finally {
      globalThis.MessageChannel = Channel;
    }
  });

  it("zombie_worker_cannot_write_after_reset: a worker that outlives terminate() reaches no listener", async () => {
    group.fill(0);
    const { host, calls, workers, completed } = harness(() => memory, { drained: [record], zombie: true });
    host.onKick();
    await settle();
    const shell = fakeShell(workers[0]!);
    workers[0]!.simulateError(new Error("renderer crashed"));
    await settle();
    // terminate() resolved, so the device was reset, but the fake shell
    // still runs: it posts a readback and pushes a completion.
    expect(calls).toContain("reset");
    expect(host.status().state).toBe("down");
    shell.readback(1, 5n, 1, 0, pixels());
    shell.complete(KGPU_COMPLETION_RETIRED, 1, 5n, 1);
    shell.complete(KGPU_COMPLETION_CONTEXT_LOST, 1, 0n, 1);
    await settle();
    expect(group.every(b => b === 0)).toBe(true);
    expect(completed).toHaveLength(0);
    expect(calls.filter(call => call === "complete")).toHaveLength(0);
  });
});

describe("WebGL 2 backend", () => {
  it("reports a lost context to its owner once, and stays lost", () => {
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    let losses = 0;
    const backend = createWebgl2Backend(context, () => { losses++; });
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 4, 4, 0, 0, false)).toBe(0);
    expect(backend.isLost()).toBe(false);
    context.canvas!.dispatchEvent(new Event("kgpu-test-lose"));
    context.canvas!.dispatchEvent(new Event("webglcontextlost"));
    expect(losses).toBe(1);
    expect(backend.isLost()).toBe(true);
    // Nothing new is allocated on a lost renderer.
    expect(backend.createContext(2)).toBe(-EIO);
    expect(backend.createSurface(1, 2, 4, 4, 0, 0, false)).toBe(-EIO);
  });

  it("refused_bind_never_reaches_the_display", () => {
    // Task 8b (the Task 3 concern): the presenter draws into the default
    // framebuffer, shared by every context, so nothing else may. Between
    // runs GL holds an incomplete sentinel framebuffer, never the default
    // one: a guest bind WebGL refuses (here, of a framebuffer deleted
    // behind the backend's back) leaves the sentinel, so the run's clear,
    // draw target and readPixels fail with INVALID_FRAMEBUFFER_OPERATION,
    // which the run's check reports, and touch no presented frame.
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const gl = context.gl as any;
    const made: unknown[] = [];
    const create = gl.createFramebuffer.bind(gl);
    gl.createFramebuffer = () => { const f = create(); made.push(f); return f; };
    const binds: unknown[] = [];
    const bind = gl.bindFramebuffer.bind(gl);
    gl.bindFramebuffer = (target: number, f: unknown) => { binds.push(f); bind(target, f); };
    const backend = createWebgl2Backend(context, () => {});
    const sentinel = made[0];
    expect(gl.bindings().drawFramebuffer).toBe(sentinel);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 4, 4, 0, 0, false)).toBe(0);
    backend.bindSurface(1, 1);
    expect(backend.clear(1, 0x4000)).toBe(0);
    expect(backend.getError()).toBe(0);
    backend.releaseBindings();
    expect(gl.bindings().drawFramebuffer).toBe(sentinel);
    // The surface's framebuffer goes away under the backend: binding it
    // is refused (INVALID_OPERATION, the flag the run's check finds), and
    // the sentinel stays bound, incomplete, so the clear and the read
    // that follow reach no image.
    gl.deleteFramebuffer(made[1]);
    expect(backend.clear(1, 0x4000)).toBe(0);
    expect(backend.getError()).toBe(0x0502);
    expect(gl.bindings().drawFramebuffer).toBe(sentinel);
    expect(gl.checkFramebufferStatus(0x8ca9)).not.toBe(0x8cd5);
    const out = new Uint8Array(4 * 4 * 4);
    // The refused bind left the binding cache naming the sentinel GL holds
    // (Task 8b review I1), so the read tries the surface again, is refused
    // again (INVALID_OPERATION, the flag GL keeps first), and reads from
    // the sentinel, which fails too: nothing is read.
    backend.readPixels(1, 0, 0, 4, 4, out);
    expect(backend.getError()).toBe(0x0502);
    expect(gl.bindings().readFramebuffer).toBe(sentinel);
    expect(gl.checkFramebufferStatus(0x8ca8)).not.toBe(0x8cd5);
    expect(out.every(b => b === 0)).toBe(true);
    // Nothing but the presenter ever binds the default framebuffer.
    expect(binds.includes(null)).toBe(false);
  });

  /** The double, with every framebuffer it makes recorded, and every call
   * that draws, clears, reads or attaches checked: GL's binding for it must
   * never be the default framebuffer (null), which only `present` binds. */
  function sentinelDouble() {
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const gl = context.gl as any;
    const made: any[] = [];
    const create = gl.createFramebuffer.bind(gl);
    gl.createFramebuffer = () => { const f = create(); made.push(f); return f; };
    const reachedDefault: string[] = [];
    for (const name of ["clear", "drawArrays", "drawElements", "readPixels", "copyTexImage2D", "copyTexSubImage2D",
      "framebufferTexture2D", "framebufferRenderbuffer", "blitFramebuffer"]) {
      const call = gl[name].bind(gl);
      gl[name] = (...args: unknown[]) => {
        const { drawFramebuffer, readFramebuffer } = gl.bindings();
        if (drawFramebuffer === null || readFramebuffer === null) reachedDefault.push(name);
        return call(...args);
      };
    }
    return { context, gl, made, reachedDefault };
  }
  const COLOR_ATTACHMENT0 = 0x8ce0, TEXTURE = 0x1702;

  it("refused_bind_attach_carries_no_image_across_contexts", () => {
    // Task 8b review I1 (a): context 1 binds a framebuffer WebGL refuses,
    // then attaches its texture. Attached to the sentinel, the texture
    // would make it complete, and context 2's own refused bind would then
    // clear it and read it back. The attach is skipped, a failed check
    // replaces the sentinel, and context 2's clear and read reach nothing.
    const { context, gl, made, reachedDefault } = sentinelDouble();
    const backend = createWebgl2Backend(context, () => {});
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createContext(2)).toBe(0);
    expect(backend.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    const texels = new Uint8Array(4 * 4 * 4).fill(0x11);
    expect(backend.textureImage(1, 5, TEXTURE_2D, 0, RGBA, 4, 4, RGBA, UNSIGNED_BYTE, texels)).toBe(0);
    expect(backend.createFramebuffer(1, 7)).toBe(0);
    gl.deleteFramebuffer(made.at(-1));
    backend.bindFramebuffer(1, 7);
    expect(backend.framebufferAttach(1, 7, COLOR_ATTACHMENT0, TEXTURE, 5, TEXTURE_2D, 0)).toBe(0);
    expect(backend.getError()).toBe(0x0502);
    expect(backend.getError()).toBe(0);
    // Context 1's check failed: the executor faults it and forgets state,
    // and the next run starts with every binding released.
    backend.forgetState();
    backend.releaseBindings();
    const sentinel = gl.bindings().drawFramebuffer;
    expect(sentinel.color).toBe(null);
    expect(gl.checkFramebufferStatus(0x8ca9)).not.toBe(0x8cd5);
    expect(backend.createSurface(2, 1, 4, 4, 0, 0, false)).toBe(0);
    expect(backend.createFramebuffer(2, 9)).toBe(0);
    gl.deleteFramebuffer(made.at(-1));
    backend.bindFramebuffer(2, 9);
    backend.clearColor(2, 1, 0, 0, 1);
    expect(backend.clear(2, 0x4000)).toBe(0);
    expect(backend.getError()).toBe(0x0502);
    const out = new Uint8Array(4 * 4 * 4);
    backend.readPixels(2, 0, 0, 4, 4, out);
    expect(backend.getError()).toBe(0x0502);
    expect(out.every(b => b === 0)).toBe(true);
    expect(gl.bindings().drawFramebuffer.color).toBe(null);
    // Context 1's texture is as it was, read through a framebuffer of its
    // own (the backend's tables outlive the executor's fault).
    expect(backend.createFramebuffer(1, 8)).toBe(0);
    backend.bindFramebuffer(1, 8);
    expect(backend.framebufferAttach(1, 8, COLOR_ATTACHMENT0, TEXTURE, 5, TEXTURE_2D, 0)).toBe(0);
    backend.readPixels(1, 0, 0, 4, 4, out);
    expect(backend.getError()).toBe(0);
    expect(out.every(b => b === 0x11)).toBe(true);
    expect(reachedDefault).toEqual([]);
  });

  it("deleting_the_bound_fbo_after_a_refused_bind_keeps_the_default_framebuffer_unreachable", () => {
    // Task 8b review I1 (b): the run's own framebuffer X is bound when a
    // bind of Y is refused; deleting X makes WebGL bind the default
    // framebuffer, so the run's next clear must not skip its bind and
    // reach the display's drawing buffer.
    const { context, gl, made, reachedDefault } = sentinelDouble();
    const backend = createWebgl2Backend(context, () => {});
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(backend.textureImage(1, 5, TEXTURE_2D, 0, RGBA, 4, 4, RGBA, UNSIGNED_BYTE, null)).toBe(0);
    expect(backend.createFramebuffer(1, 7)).toBe(0);
    backend.bindFramebuffer(1, 7);
    expect(backend.framebufferAttach(1, 7, COLOR_ATTACHMENT0, TEXTURE, 5, TEXTURE_2D, 0)).toBe(0);
    expect(backend.clear(1, 0x4000)).toBe(0);
    expect(backend.getError()).toBe(0);
    expect(backend.createFramebuffer(1, 8)).toBe(0);
    gl.deleteFramebuffer(made.at(-1));
    backend.bindFramebuffer(1, 8);
    expect(backend.clear(1, 0x4000)).toBe(0);
    expect(backend.getError()).toBe(0x0502);
    backend.destroyFramebuffer(1, 7);
    expect(gl.bindings().drawFramebuffer).not.toBe(null);
    expect(backend.clear(1, 0x4000)).toBe(0);
    const out = new Uint8Array(4 * 4 * 4);
    backend.readPixels(1, 0, 0, 4, 4, out);
    backend.getError();
    expect(gl.bindings().drawFramebuffer).not.toBe(null);
    expect(gl.bindings().readFramebuffer).not.toBe(null);
    expect(reachedDefault).toEqual([]);
  });

  it("refused_bind_between_presents_changes_and_reads_no_frame", () => {
    // Task 8b review M7: a run's refused bind, clear, draw and read
    // between two presents neither changes a presented frame nor reads
    // one back. The double has no default framebuffer to hold pixels, so
    // the frame is checked by what reaches it: only `present` binds it,
    // every call `present` makes with it bound is the same for both
    // frames, and nothing else runs while it is bound.
    const { context, gl, made, reachedDefault } = sentinelDouble();
    let taken = 0;
    Object.assign(context.canvas!, { width: 0, height: 0, transferToImageBitmap: () => ({ frame: ++taken }) });
    /** Every call made while GL's draw or read binding is the default
     * framebuffer, with its arguments. */
    const onDefault: string[] = [];
    const inner = gl as Record<string, (...args: unknown[]) => unknown>;
    for (const name of ["clear", "drawArrays", "drawElements", "readPixels", "uniform1iv", "uniform2iv", "uniform4iv",
      "bindTexture", "bindSampler", "useProgram", "viewport", "colorMask", "disable"]) {
      const call = inner[name]!.bind(gl);
      inner[name] = (...args: unknown[]) => {
        const { drawFramebuffer, readFramebuffer } = gl.bindings();
        if (drawFramebuffer === null || readFramebuffer === null) {
          onDefault.push(`${name}(${args.map(a => (ArrayBuffer.isView(a) ? `[${Array.from(a as Int32Array)}]` : typeof a === "object" ? "obj" : String(a))).join(",")})`);
        }
        return call(...args);
      };
    }
    const backend = createWebgl2Backend(context, () => {}, { display: true });
    const frame = {
      source: 0, sourceArg: 0, src: [0, 0, 4, 4] as [number, number, number, number], mode: [4, 4] as [number, number],
      cursor: 0, cursorBo: 0, cursorRect: [0, 0, 0, 0] as [number, number, number, number], gamma: false,
      display: [4, 4] as [number, number], viewport: [0, 0, 4, 4] as [number, number, number, number],
    };
    const present = () => {
      onDefault.length = 0;
      expect(backend.present(frame)).toBe(1);
      while (gl.getError() !== 0); // the double cannot draw into the default framebuffer
      expect(gl.bindings().drawFramebuffer).not.toBe(null);
      return { frame: backend.takeFrame(), calls: [...onDefault] };
    };
    const first = present();
    expect(first.frame?.bitmap).toEqual({ frame: 1 });
    expect(first.calls.some(call => call.startsWith("drawArrays("))).toBe(true);
    reachedDefault.length = 0;
    onDefault.length = 0;
    // A context's run: its surface's framebuffer goes away under the
    // backend between runs (every real deletion goes through the backend,
    // which binds the sentinel), so the bind is refused, then a clear, a
    // draw and a read.
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 4, 4, 0, 0, false)).toBe(0);
    backend.bindSurface(1, 1);
    backend.releaseBindings();
    gl.deleteFramebuffer(made.at(-1));
    backend.clearColor(1, 1, 0, 0, 1);
    expect(backend.clear(1, 0x4000)).toBe(0);
    backend.draw(1, 4, 0, 3);
    const out = new Uint8Array(4 * 4 * 4);
    backend.readPixels(1, 0, 0, 4, 4, out);
    expect(backend.getError()).toBe(0x0502);
    backend.forgetState();
    backend.releaseBindings();
    expect(out.every(b => b === 0)).toBe(true);
    expect(reachedDefault).toEqual([]);
    expect(onDefault).toEqual([]);
    const second = present();
    expect(second.frame?.bitmap).toEqual({ frame: 2 });
    expect(second.calls).toEqual(first.calls);
  });

  it("bo_storage_is_zeroed_device_storage_left_unbound", () => {
    // Slice 5 ruling G9: an RGBA8 or RGB8 texture per kgpu BO, zeroed, in
    // no context's table, and never left bound for a context run.
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const gl = context.gl as any;
    const made: any[] = [];
    const create = gl.createTexture.bind(gl);
    gl.createTexture = () => { const t = create(); made.push(t); return t; };
    const backend = createWebgl2Backend(context, () => {});
    expect(backend.boCreate(3, 8, 4, false)).toBe(0);
    expect(backend.boCreate(4, 2, 2, true)).toBe(0);
    expect(gl.getError()).toBe(0);
    const [rgba, rgb] = made;
    const image = (t: any) => t.images.get(`${0x0de1}:0`);
    expect([image(rgba).width, image(rgba).height, image(rgba).format]).toEqual([8, 4, 0x1908]);
    expect(image(rgb).format).toBe(0x1907);
    expect(image(rgba).data.every((b: number) => b === 0)).toBe(true);
    expect(gl.bindings().textures).toEqual([]);
    expect(() => backend.boCreate(3, 8, 4, false)).toThrow(/already has storage/);
    backend.boDestroy(3);
    expect(rgba.deleted).toBe(true);
    expect(rgb.deleted).toBe(false);
  });

  it("throws on a fence id it never made, rather than report a lost renderer", () => {
    // Review of Task 1, minor 3: the executor reads any negative status as
    // a lost renderer and faults every context with EIO, without a reset.
    // An unknown id is a shell or executor defect, so it fails the worker.
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const backend = createWebgl2Backend(context, () => {});
    const fence = backend.fenceInsert();
    expect(fence).toBeGreaterThan(0);
    expect(() => backend.fenceStatus(fence + 1)).toThrow(/unknown kgpu fence/);
    backend.fenceDelete(fence);
    expect(() => backend.fenceStatus(fence)).toThrow(/unknown kgpu fence/);
  });

  /** The double, with every renderbuffer deletion and every renderbuffer
   * given storage recorded. */
  function recordedDouble() {
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const inner = context.gl as unknown as Record<string, (...args: unknown[]) => unknown>;
    const deleted: unknown[] = [];
    const storage: DoubleRenderbuffer[] = [];
    let bound: DoubleRenderbuffer | null = null;
    const gl = new Proxy(inner, {
      get(target, key) {
        if (key === "deleteRenderbuffer") return (rb: unknown) => { deleted.push(rb); inner.deleteRenderbuffer!(rb); };
        if (key === "bindRenderbuffer") return (t: number, rb: DoubleRenderbuffer) => { bound = rb; inner.bindRenderbuffer!(t, rb); };
        if (key === "renderbufferStorage") {
          return (...args: unknown[]) => { inner.renderbufferStorage!(...args); if (bound) storage.push(bound); };
        }
        return Reflect.get(target, key);
      },
    });
    return { context: { gl: gl as unknown as typeof context.gl, canvas: context.canvas }, deleted, storage };
  }

  const read = (backend: ReturnType<typeof createWebgl2Backend>, context: number, w: number, h: number) => {
    const out = new Uint8Array(w * h * 4).fill(0xee);
    return { status: backend.readPixels(context, 0, 0, w, h, out), pixels: Array.from(out) };
  };
  const fill = (rgba: number[], count: number) => Array.from({ length: count }, () => rgba).flat();

  it("keeps each context's named surfaces at their own sizes", () => {
    const backend = createWebgl2Backend(recordedDouble().context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createContext(1)).toBe(-EEXIST);
    expect(backend.createContext(2)).toBe(0);
    expect(backend.createSurface(1, 5, 2, 2, 0, 0, false)).toBe(0);
    expect(backend.createSurface(1, 5, 2, 2, 0, 0, false)).toBe(-EEXIST);
    expect(backend.createSurface(1, 6, 3, 1, 0, 0, false)).toBe(0);
    // Names are per context.
    expect(backend.createSurface(2, 5, 1, 1, 0, 0, false)).toBe(0);
    expect(backend.createSurface(3, 5, 1, 1, 0, 0, false)).toBe(-ENOENT);

    backend.bindSurface(1, 5);
    backend.clearColor(1, 1, 0, 0, 1);
    backend.clear(1, 0x4000);
    backend.bindSurface(2, 5);
    backend.clearColor(2, 0, 1, 0, 1);
    backend.clear(2, 0x4000);
    // Clear color is context state: rebinding keeps it.
    backend.bindSurface(1, 6);
    backend.clearColor(1, 0, 0, 1, 1);
    backend.clear(1, 0x4000);

    expect(read(backend, 1, 3, 1)).toEqual({ status: 0, pixels: fill([0, 0, 255, 255], 3) });
    backend.bindSurface(1, 5);
    expect(read(backend, 1, 2, 2)).toEqual({ status: 0, pixels: fill([255, 0, 0, 255], 4) });
    expect(read(backend, 2, 1, 1)).toEqual({ status: 0, pixels: [0, 255, 0, 255] });
  });

  it("has no surface bound after binding 0 or destroying the bound one", () => {
    const { context, deleted } = recordedDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(read(backend, 1, 1, 1).status).toBe(-ENOENT);
    expect(backend.createSurface(1, 1, 1, 1, 0, 0, false)).toBe(0);
    expect(read(backend, 1, 1, 1).status).toBe(-ENOENT);
    backend.bindSurface(1, 1);
    expect(read(backend, 1, 1, 1).status).toBe(0);
    backend.bindSurface(1, 0);
    expect(read(backend, 1, 1, 1).status).toBe(-ENOENT);
    backend.bindSurface(1, 1);
    backend.destroySurface(1, 1);
    expect(deleted).toHaveLength(1);
    expect(read(backend, 1, 1, 1).status).toBe(-ENOENT);
    // The name is free again.
    expect(backend.createSurface(1, 1, 1, 1, 0, 0, false)).toBe(0);
  });

  it("clears only inside the scissor box, through the write masks", () => {
    const backend = createWebgl2Backend(recordedDouble().context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 4, 4, 0, 0, false)).toBe(0);
    backend.bindSurface(1, 1);
    backend.clearColor(1, 1, 0, 0, 1);
    backend.clear(1, 0x4000);
    backend.scissor(1, 1, 1, 2, 2);
    backend.setEnabled(1, SCISSOR_TEST, 1);
    backend.colorMask(1, 0, 1, 0, 1);
    backend.clearColor(1, 0, 1, 1, 1);
    backend.clear(1, 0x4000);
    const inside = (i: number) => [1, 2].includes(i % 4) && [1, 2].includes(Math.floor(i / 4));
    expect(read(backend, 1, 4, 4)).toEqual({
      status: 0,
      pixels: Array.from({ length: 16 }, (_, i) => (inside(i) ? [255, 255, 0, 255] : [255, 0, 0, 255])).flat(),
    });
    // The state is the context's: another context clears everything.
    expect(backend.createContext(2)).toBe(0);
    expect(backend.createSurface(2, 1, 2, 1, 0, 0, false)).toBe(0);
    backend.bindSurface(2, 1);
    backend.clearColor(2, 0, 0, 1, 1);
    backend.clear(2, 0x4000);
    expect(read(backend, 2, 2, 1)).toEqual({ status: 0, pixels: fill([0, 0, 255, 255], 2) });
    // And turning the test off clears the whole surface again.
    backend.setEnabled(1, SCISSOR_TEST, 0);
    backend.colorMask(1, 1, 1, 1, 1);
    backend.clear(1, 0x4000);
    expect(read(backend, 1, 4, 4)).toEqual({ status: 0, pixels: fill([0, 255, 255, 255], 16) });
  });

  it("gives a surface the depth and stencil buffers of its config, and clears them", () => {
    const { context, storage } = recordedDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 2, 2, 0, 0, false)).toBe(0);
    expect(backend.createSurface(1, 2, 2, 2, 24, 0, false)).toBe(0);
    expect(backend.createSurface(1, 3, 2, 2, 24, 8, false)).toBe(0);
    // RGBA8 for each, then DEPTH_COMPONENT24 and DEPTH24_STENCIL8.
    expect(storage.map(s => s.format)).toEqual([RGBA8, RGBA8, DEPTH_COMPONENT24, RGBA8, DEPTH24_STENCIL8]);
    backend.bindSurface(1, 3);
    backend.clearDepth(1, 0.25);
    backend.clearStencil(1, 0x1ff);
    backend.stencilMask(1, 0x0f, 0xff);
    backend.clear(1, 0x100 | 0x400);
    const depthStencil = storage[4]!;
    expect(Array.from(depthStencil.depth!)).toEqual([0.25, 0.25, 0.25, 0.25]);
    // The stencil value masked to its 8 bits, through the front writemask.
    expect(Array.from(depthStencil.stencil!)).toEqual([0x0f, 0x0f, 0x0f, 0x0f]);
    // A depth mask of false keeps the depth buffer.
    backend.depthMask(1, 0);
    backend.clearDepth(1, 1);
    backend.clear(1, 0x100);
    expect(Array.from(depthStencil.depth!)).toEqual([0.25, 0.25, 0.25, 0.25]);
    // The executor never asks for another size, but the backend refuses one.
    expect(backend.createSurface(1, 4, 2, 2, 16, 0, false)).toBe(-EINVAL);
  });

  it("answers the renderer's parameters, one component at a time", () => {
    const backend = createWebgl2Backend(createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0]);
    expect(backend.getParameter(0x0d33, 0)).toBeGreaterThanOrEqual(4096);
    expect(backend.getParameter(0x846d, 0)).toBe(1);
    expect(backend.getParameter(0x846d, 1)).toBe(64);
    expect(backend.getParameter(0x846d, 2)).toBeNaN();
  });

  /** The double, with every texture it creates recorded. */
  function textureDouble() {
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const inner = context.gl as unknown as Record<string, (...args: unknown[]) => unknown>;
    const textures: DoubleTexture[] = [];
    const gl = new Proxy(inner, {
      get(target, key) {
        if (key === "createTexture") return () => { const t = inner.createTexture!() as DoubleTexture; textures.push(t); return t; };
        return Reflect.get(target, key);
      },
    });
    return { context: { gl: gl as unknown as typeof context.gl, canvas: context.canvas }, textures };
  }
  const TEXTURE_2D = 0x0de1, TEXTURE_CUBE_MAP = 0x8513, CUBE_NEGATIVE_Y = 0x8518;
  const RGB = 0x1907, RGBA = 0x1908, LUMINANCE = 0x1909, UNSIGNED_BYTE = 0x1401, US_565 = 0x8363;

  it("uploads tight rows into each context's textures, at UNPACK_ALIGNMENT 1", () => {
    const { context, textures } = textureDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(backend.createTexture(1, 5, TEXTURE_2D)).toBe(-EEXIST);
    expect(backend.createTexture(2, 5, TEXTURE_2D)).toBe(-ENOENT);
    // A 3x2 RGB image is 9-byte rows; at the default alignment of 4 the
    // double would read the second row from byte 12.
    const rgb = Uint8Array.from({ length: 18 }, (_, i) => i);
    expect(backend.textureImage(1, 5, TEXTURE_2D, 0, RGB, 3, 2, RGB, UNSIGNED_BYTE, rgb)).toBe(0);
    const image = textures[0]!.images.get(`${TEXTURE_2D}:0`)!;
    expect([image.width, image.height, image.format, image.type]).toEqual([3, 2, RGB, UNSIGNED_BYTE]);
    expect(Array.from(image.data)).toEqual(Array.from(rgb));
    expect(backend.textureSubImage(1, 5, TEXTURE_2D, 0, 1, 1, 2, 1, RGB, UNSIGNED_BYTE, Uint8Array.of(90, 91, 92, 93, 94, 95))).toBe(0);
    expect(Array.from(image.data.subarray(12))).toEqual([90, 91, 92, 93, 94, 95]);
    // Unspecified contents, and a packed type handed on as 16-bit pixels.
    expect(backend.textureImage(1, 5, TEXTURE_2D, 1, RGB, 1, 1, RGB, US_565, null)).toBe(0);
    expect(backend.textureSubImage(1, 5, TEXTURE_2D, 1, 0, 0, 1, 1, RGB, US_565, Uint8Array.of(0x1f, 0xf8))).toBe(0);
    expect(Array.from(textures[0]!.images.get(`${TEXTURE_2D}:1`)!.data)).toEqual([0x1f, 0xf8]);
    // What the renderer refuses faults the call: a region outside the image.
    expectPendingRefusal(backend, backend.textureSubImage(1, 5, TEXTURE_2D, 1, 1, 0, 1, 1, RGB, US_565, Uint8Array.of(0, 0)));
    // Parameters, mipmaps and deletion.
    expect(backend.textureParam(1, 5, 0x2802, 0x812f)).toBe(0);
    expect(textures[0]!.params.get(0x2802)).toBe(0x812f);
    // A value the renderer refuses faults that command, not a later one.
    expectPendingRefusal(backend, backend.textureParam(1, 5, 0x2802, 0x2600));
    expect(textures[0]!.params.get(0x2802)).toBe(0x812f);
    expect(backend.textureParam(1, 9, 0x2802, 0x812f)).toBe(-ENOENT);
    expect(backend.textureImage(1, 5, TEXTURE_2D, 0, RGBA, 4, 2, RGBA, UNSIGNED_BYTE, null)).toBe(0);
    expect(backend.generateMipmap(1, 5)).toBe(0);
    expect([1, 2].map(l => textures[0]!.images.get(`${TEXTURE_2D}:${l}`)).map(i => [i!.width, i!.height])).toEqual([[2, 1], [1, 1]]);
    backend.destroyTexture(1, 5);
    expect(textures[0]!.deleted).toBe(true);
    expect(backend.generateMipmap(1, 5)).toBe(-ENOENT);
  });

  it("sets OpenGL ES 3.0's texture parameters, and gives immutable storage", () => {
    const { context, textures } = textureDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    // A level range by the integer call, a level of detail by the float
    // one, and depth comparison.
    const BASE_LEVEL = 0x813c, MAX_LEVEL = 0x813d, MIN_LOD = 0x813a, COMPARE_MODE = 0x884c;
    expect(backend.textureParam(1, 5, BASE_LEVEL, 1)).toBe(0);
    expect(backend.textureParam(1, 5, MAX_LEVEL, 2)).toBe(0);
    expect(backend.textureParamF(1, 5, MIN_LOD, -0.5)).toBe(0);
    expect(backend.textureParam(1, 5, COMPARE_MODE, 0x884e)).toBe(0);
    expect([BASE_LEVEL, MAX_LEVEL, MIN_LOD, COMPARE_MODE].map(p => textures[0]!.params.get(p))).toEqual([1, 2, -0.5, 0x884e]);
    expect(backend.textureParamF(1, 9, MIN_LOD, 0)).toBe(-ENOENT);
    // Storage of three RGBA8 levels: every level at once, after which an
    // image specification is refused and a sub-image is not.
    const RGBA8 = 0x8058;
    expect(backend.texStorage(1, 5, TEXTURE_2D, 3, RGBA8, 4, 2, 1)).toBe(0);
    expect(textures[0]!.immutableLevels).toBe(3);
    expect([0, 1, 2].map(l => textures[0]!.images.get(`${TEXTURE_2D}:${l}`)).map(i => [i!.width, i!.height]))
      .toEqual([[4, 2], [2, 1], [1, 1]]);
    expectPendingRefusal(backend, backend.textureImage(1, 5, TEXTURE_2D, 0, RGBA, 4, 2, RGBA, UNSIGNED_BYTE, null));
    expect(backend.textureSubImage(1, 5, TEXTURE_2D, 1, 0, 0, 2, 1, RGBA, UNSIGNED_BYTE, new Uint8Array(8))).toBe(0);
    // A 2D array's layers stay at every level.
    const TEXTURE_2D_ARRAY = 0x8c1a, R8 = 0x8229;
    expect(backend.createTexture(1, 6, TEXTURE_2D_ARRAY)).toBe(0);
    expect(backend.texStorage(1, 6, TEXTURE_2D_ARRAY, 2, R8, 2, 2, 3)).toBe(0);
    expect(textures[1]!.images.get(`${TEXTURE_2D_ARRAY}:1`)).toMatchObject({ width: 1, height: 1, depth: 3 });
    expect(backend.texStorage(1, 9, TEXTURE_2D, 1, RGBA8, 1, 1, 1)).toBe(-ENOENT);
  });

  it("keeps each context's sampler objects, and releases them with it", () => {
    const { context } = textureDouble();
    const inner = context.gl as unknown as Record<string, (...args: unknown[]) => unknown>;
    const samplers: { params: Map<number, number>; deleted: boolean }[] = [];
    const create = inner.createSampler!.bind(inner);
    inner.createSampler = () => { const s = create() as (typeof samplers)[number]; samplers.push(s); return s; };
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    const WRAP_S = 0x2802, CLAMP_TO_EDGE = 0x812f, MIN_LOD = 0x813a;
    expect(backend.createSampler(1, 3)).toBe(0);
    expect(backend.createSampler(1, 3)).toBe(-EEXIST);
    expect(backend.createSampler(2, 3)).toBe(-ENOENT);
    // An enum by the integer call, a level of detail by the float one.
    expect(backend.samplerParam(1, 3, WRAP_S, CLAMP_TO_EDGE)).toBe(0);
    expect(backend.samplerParamF(1, 3, MIN_LOD, -0.5)).toBe(0);
    expect([samplers[0]!.params.get(WRAP_S), samplers[0]!.params.get(MIN_LOD)]).toEqual([CLAMP_TO_EDGE, -0.5]);
    expect(backend.samplerParam(1, 4, WRAP_S, CLAMP_TO_EDGE)).toBe(-ENOENT);
    expect(backend.samplerParamF(1, 4, MIN_LOD, 0)).toBe(-ENOENT);
    backend.samplerBind(1, 2, 3);
    backend.destroySampler(1, 3);
    expect(samplers[0]!.deleted).toBe(true);
    expect(backend.samplerParam(1, 3, WRAP_S, CLAMP_TO_EDGE)).toBe(-ENOENT);
    // A context's samplers go with it.
    expect(backend.createSampler(1, 5)).toBe(0);
    backend.destroyContext(1);
    expect(samplers[1]!.deleted).toBe(true);
  });

  it("copies textures from the context's bound surface, and releases them with it", () => {
    const { context, textures } = textureDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 2, 2, 0, 0, false)).toBe(0);
    expect(backend.createTexture(1, 7, TEXTURE_CUBE_MAP)).toBe(0);
    // No surface bound: the copy has nothing to read.
    expect(backend.textureCopy(1, 7, CUBE_NEGATIVE_Y, 0, LUMINANCE, 0, 0, 2, 2)).toBe(-ENOENT);
    backend.bindSurface(1, 1);
    backend.clearColor(1, 1, 0.5, 0, 1);
    backend.clear(1, 0x4000);
    expect(backend.textureCopy(1, 7, CUBE_NEGATIVE_Y, 0, LUMINANCE, 0, 0, 2, 2)).toBe(0);
    const face = textures[0]!.images.get(`${CUBE_NEGATIVE_Y}:0`)!;
    expect([face.format, face.type, ...face.data]).toEqual([LUMINANCE, UNSIGNED_BYTE, 255, 255, 255, 255]);
    expect(backend.textureCopySub(1, 7, CUBE_NEGATIVE_Y, 0, 1, 1, 5, 5, 1, 1)).toBe(0);
    // Outside the surface WebGL 2 reads zeros.
    expect(Array.from(face.data)).toEqual([255, 255, 255, 0]);
    backend.destroyContext(1);
    expect(textures[0]!.deleted).toBe(true);
  });

  it("blits copies between component sizes, which the double refuses as one copy (Ruling S17)", () => {
    const { context, textures } = textureDouble();
    const backend = createWebgl2Backend(context);
    const US_4444 = 0x8033, LUMINANCE_ALPHA = 0x190a, ENOTSUP = 95;
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 2, 2, 0, 0, false)).toBe(0);
    backend.bindSurface(1, 1);
    backend.clearColor(1, 0.2, 0.4, 0.6, 1);
    expect(backend.clear(1, 0x4000)).toBe(0);
    // The RGBA8 surface into a 4444 image: ES 3.0.6 §3.8.5 refuses one copy.
    expect(backend.createTexture(1, 3, TEXTURE_2D)).toBe(0);
    expect(backend.textureImage(1, 3, TEXTURE_2D, 0, RGBA, 2, 2, RGBA, US_4444, null)).toBe(0);
    expectPendingRefusal(backend, backend.textureCopySub(1, 3, TEXTURE_2D, 0, 0, 0, 0, 0, 2, 2));
    // A blit converts it: (3, 6, 9, 15) of 15 is 0x369f, little-endian. The
    // context's scissor (here a 0x0 box, on) does not apply.
    backend.scissor(1, 0, 0, 0, 0);
    backend.setEnabled(1, 0x0c11, 1);
    expect(backend.textureBlitSub(1, 3, TEXTURE_2D, 0, 1, 0, 0, 0, 1, 2)).toBe(0);
    const image = textures[0]!.images.get(`${TEXTURE_2D}:0`)!;
    expect(Array.from(image.data)).toEqual([0, 0, 0x9f, 0x36, 0, 0, 0x9f, 0x36]);
    // A luminance-alpha image cannot be a blit target: nothing is written,
    // the GL error state stays clean, and the executor copies another way.
    expect(backend.createTexture(1, 4, TEXTURE_2D)).toBe(0);
    expect(backend.textureImage(1, 4, TEXTURE_2D, 0, LUMINANCE_ALPHA, 2, 2, LUMINANCE_ALPHA, UNSIGNED_BYTE, null)).toBe(0);
    expect(backend.textureBlitSub(1, 4, TEXTURE_2D, 0, 0, 0, 0, 0, 2, 2)).toBe(-ENOTSUP);
    expect(Array.from(textures[1]!.images.get(`${TEXTURE_2D}:0`)!.data)).toEqual(new Array(8).fill(0));
    expect(backend.textureSubImage(1, 4, TEXTURE_2D, 0, 0, 0, 1, 1, LUMINANCE_ALPHA, UNSIGNED_BYTE, Uint8Array.of(3, 255))).toBe(0);
    // A copy that keeps every size is one copy.
    expect(backend.textureCopySub(1, 4, TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1)).toBe(0);
    expect(Array.from(textures[1]!.images.get(`${TEXTURE_2D}:0`)!.data.subarray(0, 2))).toEqual([51, 255]);
    backend.destroyContext(1);
  });

  it("refuses only a copy into the very image it reads: same texture, face and level", () => {
    const { context } = textureDouble();
    const backend = createWebgl2Backend(context);
    const TEXTURE = 0x1702, COLOR0 = 0x8ce0, CUBE_POSITIVE_X = 0x8515, CUBE_NEGATIVE_X = 0x8516;
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createTexture(1, 1, TEXTURE_2D)).toBe(0);
    expect(backend.textureImage(1, 1, TEXTURE_2D, 0, RGBA, 2, 2, RGBA, UNSIGNED_BYTE, null)).toBe(0);
    expect(backend.textureImage(1, 1, TEXTURE_2D, 1, RGBA, 1, 1, RGBA, UNSIGNED_BYTE, null)).toBe(0);
    expect(backend.createFramebuffer(1, 1)).toBe(0);
    expect(backend.framebufferAttach(1, 1, COLOR0, TEXTURE, 1, TEXTURE_2D, 0)).toBe(0);
    backend.bindFramebuffer(1, 1);
    // Level 1 is another image of the texture; level 0 is the one read.
    expect(backend.textureCopySub(1, 1, TEXTURE_2D, 1, 0, 0, 0, 0, 1, 1)).toBe(0);
    expectPendingRefusal(backend, backend.textureCopySub(1, 1, TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1));
    // Likewise another face of a cube map.
    expect(backend.createTexture(1, 2, TEXTURE_CUBE_MAP)).toBe(0);
    for (const face of [CUBE_POSITIVE_X, CUBE_NEGATIVE_X]) {
      expect(backend.textureImage(1, 2, face, 0, RGBA, 2, 2, RGBA, UNSIGNED_BYTE, null)).toBe(0);
    }
    expect(backend.framebufferAttach(1, 1, COLOR0, TEXTURE, 2, CUBE_POSITIVE_X, 0)).toBe(0);
    expect(backend.textureCopySub(1, 2, CUBE_NEGATIVE_X, 0, 0, 0, 0, 0, 2, 2)).toBe(0);
    expectPendingRefusal(backend, backend.textureCopySub(1, 2, CUBE_POSITIVE_X, 0, 0, 0, 0, 0, 2, 2));
    backend.destroyContext(1);
  });

  it("clears, reads and copies through framebuffer objects, and detaches what dies", () => {
    const { context, textures } = textureDouble();
    const backend = createWebgl2Backend(context);
    const RENDERBUFFER = 0x8d41, TEXTURE = 0x1702, COLOR0 = 0x8ce0, DEPTH = 0x8d00, STENCIL = 0x8d20;
    const RGB565 = 0x8d62, DEPTH16 = 0x81a5, STENCIL8 = 0x8d48, US_4444 = 0x8033;
    expect(backend.createContext(1)).toBe(0);
    // A texture-backed framebuffer object, with no surface at all.
    expect(backend.createTexture(1, 3, TEXTURE_2D)).toBe(0);
    expect(backend.textureImage(1, 3, TEXTURE_2D, 0, RGBA, 2, 2, RGBA, US_4444, null)).toBe(0);
    expect(backend.createFramebuffer(1, 1)).toBe(0);
    expect(backend.createFramebuffer(1, 1)).toBe(-EEXIST);
    expect(backend.framebufferAttach(1, 1, COLOR0, TEXTURE, 3, TEXTURE_2D, 0)).toBe(0);
    expect(backend.framebufferAttach(1, 1, COLOR0, TEXTURE, 9, TEXTURE_2D, 0)).toBe(-ENOENT);
    // Unbound, a clear or read has no target.
    expect(backend.clear(1, 0x4000)).toBe(-ENOENT);
    backend.bindFramebuffer(1, 1);
    backend.clearColor(1, 0.2, 0.4, 0.6, 1);
    expect(backend.clear(1, 0x4000)).toBe(0);
    // 4-bit components: 0.2, 0.4, 0.6 are exactly 3, 6, 9 of 15.
    expect(read(backend, 1, 2, 2)).toEqual({ status: 0, pixels: fill([51, 102, 153, 255], 4) });
    // A copy from it takes the source's type (ES 3.0's effective format).
    expect(backend.createTexture(1, 4, TEXTURE_2D)).toBe(0);
    expect(backend.textureCopy(1, 4, TEXTURE_2D, 0, RGBA, 0, 0, 2, 2)).toBe(0);
    expect(textures[1]!.images.get(`${TEXTURE_2D}:0`)!.type).toBe(US_4444);
    // A renderbuffer framebuffer: RGB565 color reads back alpha 1.
    expect(backend.createRenderbuffer(1, 5)).toBe(0);
    expect(backend.renderbufferStorage(1, 5, RGB565, 2, 2)).toBe(0);
    expect(backend.createRenderbuffer(1, 6)).toBe(0);
    expect(backend.renderbufferStorage(1, 6, DEPTH16, 2, 2)).toBe(0);
    expect(backend.createFramebuffer(1, 2)).toBe(0);
    expect(backend.framebufferAttach(1, 2, COLOR0, RENDERBUFFER, 5, RENDERBUFFER, 0)).toBe(0);
    expect(backend.framebufferAttach(1, 2, DEPTH, RENDERBUFFER, 6, RENDERBUFFER, 0)).toBe(0);
    backend.bindFramebuffer(1, 2);
    backend.clearColor(1, 1, 0, 1, 0);
    expect(backend.clear(1, 0x4100)).toBe(0);
    expect(read(backend, 1, 2, 2)).toEqual({ status: 0, pixels: fill([255, 0, 255, 255], 4) });
    // Depth and stencil as different images: WebGL 2 says unsupported, so
    // the clear is refused and faults the context.
    expect(backend.createRenderbuffer(1, 7)).toBe(0);
    expect(backend.renderbufferStorage(1, 7, STENCIL8, 2, 2)).toBe(0);
    expect(backend.framebufferAttach(1, 2, STENCIL, RENDERBUFFER, 7, RENDERBUFFER, 0)).toBe(0);
    expectPendingRefusal(backend, backend.clear(1, 0x4000));
    expect(backend.framebufferAttach(1, 2, STENCIL, 0, 0, 0, 0)).toBe(0);
    expect(backend.clear(1, 0x4000)).toBe(0);
    // Back on 0 there is no surface; destroying a bound one unbinds it.
    backend.bindFramebuffer(1, 0);
    expect(backend.clear(1, 0x4000)).toBe(-ENOENT);
    backend.bindFramebuffer(1, 2);
    backend.destroyFramebuffer(1, 2);
    expect(backend.clear(1, 0x4000)).toBe(-ENOENT);
    backend.destroyRenderbuffer(1, 5);
    expect(backend.renderbufferStorage(1, 5, RGB565, 1, 1)).toBe(-ENOENT);
    backend.destroyContext(1);
  });

  it("sets a framebuffer object's draw and read buffers, and clears one buffer", () => {
    const { context } = textureDouble();
    const backend = createWebgl2Backend(context);
    const TEXTURE = 0x1702, COLOR0 = 0x8ce0, COLOR = 0x1800;
    const words = (...v: number[]) => Array.from(new Uint32Array(new Float32Array(v).buffer));
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createTexture(1, 3, TEXTURE_2D)).toBe(0);
    expect(backend.textureImage(1, 3, TEXTURE_2D, 0, RGBA, 2, 2, RGBA, UNSIGNED_BYTE, null)).toBe(0);
    expect(backend.createFramebuffer(1, 1)).toBe(0);
    expect(backend.framebufferAttach(1, 1, COLOR0, TEXTURE, 3, TEXTURE_2D, 0)).toBe(0);
    expect(backend.framebufferBuffers(1, 9, 1, COLOR0)).toBe(-ENOENT);
    backend.bindFramebuffer(1, 1);
    // A float clear of a fixed-point buffer clamps, as glClear's does.
    expect(backend.clearBuffer(1, COLOR, 0, 0, words(2, 0.2, -1, 1), 0, 0)).toBe(0);
    expect(read(backend, 1, 2, 2)).toEqual({ status: 0, pixels: fill([255, 51, 0, 255], 4) });
    // Draw buffer 0 NONE: neither clear writes it.
    expect(backend.framebufferBuffers(1, 1, 0, COLOR0)).toBe(0);
    backend.clearColor(1, 0, 0, 1, 1);
    expect(backend.clear(1, 0x4000)).toBe(0);
    expect(backend.clearBuffer(1, COLOR, 0, 0, words(0, 1, 0, 1), 0, 0)).toBe(0);
    expect(read(backend, 1, 2, 2)).toEqual({ status: 0, pixels: fill([255, 51, 0, 255], 4) });
    expect(backend.framebufferBuffers(1, 1, 1, COLOR0)).toBe(0);
    expect(backend.clear(1, 0x4000)).toBe(0);
    expect(read(backend, 1, 2, 2)).toEqual({ status: 0, pixels: fill([0, 0, 255, 255], 4) });
    backend.destroyContext(1);
  });

  it("blits between two framebuffer objects under the scissor, invalidates and stores multisampled renderbuffers", () => {
    const { context } = textureDouble();
    const inner = context.gl as unknown as Record<string, (...args: unknown[]) => unknown>;
    const calls: unknown[][] = [];
    const recorded = ["invalidateSubFramebuffer", "renderbufferStorageMultisample", "blitFramebuffer"];
    const gl = new Proxy(inner, {
      get(target, key) {
        if (typeof key === "string" && recorded.includes(key)) {
          return (...args: unknown[]) => { calls.push([key, ...args]); return inner[key]!(...args); };
        }
        return Reflect.get(target, key);
      },
    });
    const backend = createWebgl2Backend({ gl: gl as unknown as typeof context.gl, canvas: context.canvas });
    const TEXTURE = 0x1702, COLOR0 = 0x8ce0, COLOR = 0x1800, RENDERBUFFER = 0x8d41, RGBA8 = 0x8058;
    const words = (...v: number[]) => Array.from(new Uint32Array(new Float32Array(v).buffer));
    /** No resolve: a direct blit. */
    const DIRECT = [0, 0, 0, 0, 0];
    expect(backend.createContext(1)).toBe(0);
    for (const [texture, framebuffer] of [[3, 1], [4, 2]] as const) {
      expect(backend.createTexture(1, texture, TEXTURE_2D)).toBe(0);
      expect(backend.textureImage(1, texture, TEXTURE_2D, 0, RGBA, 2, 2, RGBA, UNSIGNED_BYTE, null)).toBe(0);
      expect(backend.createFramebuffer(1, framebuffer)).toBe(0);
      expect(backend.framebufferAttach(1, framebuffer, COLOR0, TEXTURE, texture, TEXTURE_2D, 0)).toBe(0);
    }
    backend.bindFramebuffer(1, 1);
    expect(backend.clearBuffer(1, COLOR, 0, 0, words(1, 0, 0, 1), 0, 0)).toBe(0);
    // The blit names both framebuffers; only the context's scissor (the
    // left column) limits it, and the bound target stays framebuffer 1.
    backend.scissor(1, 0, 0, 1, 2);
    backend.setEnabled(1, 0x0c11, 1);
    expect(backend.blitFramebuffer(1, 1, 2, [0, 0, 2, 2], [0, 0, 2, 2], 0x4000, 0x2600, DIRECT)).toBe(0);
    expect(backend.blitFramebuffer(1, 1, 9, [0, 0, 2, 2], [0, 0, 2, 2], 0x4000, 0x2600, DIRECT)).toBe(-ENOENT);
    expect(backend.blitFramebuffer(1, 0, 2, [0, 0, 2, 2], [0, 0, 2, 2], 0x4000, 0x2600, DIRECT)).toBe(-ENOENT);
    backend.bindFramebuffer(1, 2);
    const red = [255, 0, 0, 255], none = [0, 0, 0, 0];
    expect(read(backend, 1, 2, 2)).toEqual({ status: 0, pixels: [...red, ...none, ...red, ...none] });
    // An invalidation names its points by the executor's table order.
    expect(backend.invalidateFramebuffer(1, 2, 0b100011, 1, 0, 1, 2)).toBe(0);
    expect(calls.at(-1)).toEqual(["invalidateSubFramebuffer", 0x8d40, [COLOR0, 0x8d00, 0x8ce3], 1, 0, 1, 2]);
    expect(backend.invalidateFramebuffer(1, 0, 1, 0, 0, 1, 1)).toBe(-ENOENT);
    // Multisampled storage reaches WebGL with its sample count.
    expect(backend.createRenderbuffer(1, 5)).toBe(0);
    expect(backend.renderbufferStorageMultisample(1, 5, 4, RGBA8, 2, 2)).toBe(0);
    expect(calls.at(-1)).toEqual(["renderbufferStorageMultisample", RENDERBUFFER, 4, RGBA8, 2, 2]);
    expect(backend.renderbufferStorageMultisample(1, 6, 4, RGBA8, 2, 2)).toBe(-ENOENT);
    backend.destroyContext(1);
  });

  /** The double, with every buffer it creates recorded. */
  /** The double, recording the buffers and vertex array objects it
   * makes; past `vertexArrayLimit` of them, `createVertexArray` returns
   * null, as a WebGL 2 context out of memory does. */
  function bufferDouble(vertexArrayLimit = Infinity) {
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const inner = context.gl as unknown as Record<string, (...args: unknown[]) => unknown>;
    const buffers: DoubleBuffer[] = [];
    const gl = new Proxy(inner, {
      get(target, key) {
        if (key === "createBuffer") return () => { const b = inner.createBuffer!() as DoubleBuffer; buffers.push(b); return b; };
        if (key === "createVertexArray") {
          return () => {
            if (vertexArrays.length >= vertexArrayLimit) return null;
            const v = inner.createVertexArray!() as DoubleVertexArray;
            vertexArrays.push(v);
            return v;
          };
        }
        return Reflect.get(target, key);
      },
    });
    const vertexArrays: DoubleVertexArray[] = [];
    return { context: { gl: gl as unknown as typeof context.gl, canvas: context.canvas }, buffers, vertexArrays };
  }
  const STREAM_DRAW = 0x88e0, STATIC_DRAW = 0x88e4, DYNAMIC_DRAW = 0x88e8;
  /** Backend twin kinds (crates/gpu-executor `Twin`). */
  const OTHER = 0, ELEMENT = 1;
  const FLOAT = 0x1406, CURRENT_VERTEX_ATTRIB = 0x8626;

  it("fills each context's other-data twins through COPY_WRITE_BUFFER", () => {
    const { context, buffers } = bufferDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createBuffer(1, 3, OTHER)).toBe(0);
    expect(backend.createBuffer(1, 3, OTHER)).toBe(-EEXIST);
    expect(backend.createBuffer(2, 3, OTHER)).toBe(-ENOENT);
    // No data: a zero-filled store of the size.
    expect(backend.bufferData(1, 3, OTHER, 6, STREAM_DRAW, null)).toBe(0);
    expect([Array.from(buffers[0]!.data), buffers[0]!.usage]).toEqual([[0, 0, 0, 0, 0, 0], STREAM_DRAW]);
    expect(backend.bufferData(1, 3, OTHER, 4, STATIC_DRAW, Uint8Array.of(1, 2, 3, 4))).toBe(0);
    expect(backend.bufferSubData(1, 3, OTHER, 2, Uint8Array.of(9, 8))).toBe(0);
    expect([Array.from(buffers[0]!.data), buffers[0]!.usage]).toEqual([[1, 2, 9, 8], STATIC_DRAW]);
    // WebGL 2.0 "Buffer Object Binding": binding an undefined-type buffer
    // to COPY_WRITE_BUFFER makes it other data, which can never be an
    // index buffer; the element twin is another buffer (Ruling S15).
    expect(buffers[0]!.type).toBe("other");
    // What the renderer refuses faults that command: a region outside,
    // and a twin the buffer does not have.
    expectPendingRefusal(backend, backend.bufferSubData(1, 3, OTHER, 3, Uint8Array.of(0, 0)));
    expect(backend.bufferData(1, 3, ELEMENT, 1, DYNAMIC_DRAW, null)).toBe(-ENOENT);
    expect(backend.bufferData(1, 3, OTHER, 1, DYNAMIC_DRAW, null)).toBe(0);
    backend.destroyBuffer(1, 3, OTHER);
    expect(buffers[0]!.deleted).toBe(true);
    expect(backend.bufferData(1, 3, OTHER, 1, DYNAMIC_DRAW, null)).toBe(-ENOENT);
    // A destroyed context releases its buffers.
    expect(backend.createBuffer(1, 4, OTHER)).toBe(0);
    backend.destroyContext(1);
    expect(buffers[1]!.deleted).toBe(true);
  });

  it("twins_created_lazily_and_seeded: an element twin filled under the upload VAO, seeded by getBufferSubData", () => {
    const { context, buffers, vertexArrays } = bufferDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    const [contextVao] = vertexArrays;
    expect(backend.createBuffer(1, 3, OTHER)).toBe(0);
    expect(backend.bufferData(1, 3, OTHER, 4, STATIC_DRAW, Uint8Array.of(1, 2, 3, 4))).toBe(0);
    expect(backend.createBuffer(1, 3, ELEMENT)).toBe(0);
    expect(backend.createBuffer(1, 3, ELEMENT)).toBe(-EEXIST);
    const [other, element] = buffers;
    // The element twin's first bind, to ELEMENT_ARRAY_BUFFER, fixed its
    // type, with the upload VAO bound: the context's VAO is untouched.
    expect([other!.type, element!.type]).toEqual(["other", "element"]);
    const upload = vertexArrays[1]!;
    expect([upload.element, contextVao!.element]).toEqual([element, null]);
    expect(backend.seedBuffer(1, 3, OTHER, 4, STATIC_DRAW)).toBe(0);
    expect([Array.from(element!.data), element!.usage]).toEqual([[1, 2, 3, 4], STATIC_DRAW]);
    // Data ops reach each twin the executor names.
    expect(backend.bufferSubData(1, 3, ELEMENT, 1, Uint8Array.of(7))).toBe(0);
    expect(backend.bufferSubData(1, 3, OTHER, 1, Uint8Array.of(7))).toBe(0);
    expect([Array.from(other!.data), Array.from(element!.data)]).toEqual([[1, 7, 3, 4], [1, 7, 3, 4]]);
    expect(backend.bufferData(1, 3, ELEMENT, 2, DYNAMIC_DRAW, Uint8Array.of(5, 6))).toBe(0);
    expect([Array.from(element!.data), element!.usage, contextVao!.element]).toEqual([[5, 6], DYNAMIC_DRAW, null]);
    // A seed copies the whole store the executor names, and a seed of
    // more than the source holds is refused (EIO).
    expect(backend.seedBuffer(1, 3, ELEMENT, 2, DYNAMIC_DRAW)).toBe(0);
    expect(Array.from(other!.data)).toEqual([5, 6]);
    expectPendingRefusal(backend, backend.seedBuffer(1, 3, ELEMENT, 3, DYNAMIC_DRAW));
    backend.destroyBuffer(1, 3, ELEMENT);
    expect([element!.deleted, other!.deleted]).toEqual([true, false]);
    expect(backend.seedBuffer(1, 3, ELEMENT, 2, DYNAMIC_DRAW)).toBe(-ENOENT);
    backend.destroyContext(1);
    expect([other!.deleted, contextVao!.deleted]).toEqual([true, true]);
  });

  it("buffer_used_as_both_kinds: arrays read the other-data twin, in the context's own VAO", () => {
    const { context, buffers, vertexArrays } = bufferDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createContext(2)).toBe(0);
    const [vao1, vao2] = vertexArrays;
    for (const twin of [ELEMENT, OTHER]) expect(backend.createBuffer(1, 3, twin)).toBe(0);
    const [element, other] = buffers;
    expect(backend.attribPointer(1, 2, 3, 3, FLOAT, 0, 12, 4)).toBe(0);
    expect(vao1!.attribs[2]).toMatchObject({ buffer: other, size: 3, type: FLOAT, normalized: false, stride: 12, offset: 4 });
    // Each context's arrays are its own VAO's.
    expect(vao2!.attribs[2]!.buffer).toBe(null);
    expect(backend.createBuffer(2, 3, OTHER)).toBe(0);
    expect(backend.attribPointer(2, 0, 3, 4, UNSIGNED_BYTE, 1, 4, 0)).toBe(0);
    expect([vao2!.attribs[0]!.buffer, vao2!.attribs[0]!.normalized, vao1!.attribs[0]!.buffer]).toEqual([buffers[2], true, null]);
    // The element twin never reaches an array, and an array of a buffer
    // with no other-data twin, or of a layout WebGL refuses, fails.
    expect(vao1!.element).toBe(null);
    expect(element!.type).toBe("element");
    expect(backend.attribPointer(1, 1, 9, 3, FLOAT, 0, 12, 0)).toBe(-ENOENT);
    expectPendingRefusal(backend, backend.attribPointer(1, 1, 3, 3, FLOAT, 0, 6, 0));
  });

  it("deletes each twin under the VAO that holds it, and reads stores back (Ruling F8b)", () => {
    const { context, buffers, vertexArrays } = bufferDouble();
    const backend = createWebgl2Backend(context);
    for (const c of [1, 2]) expect(backend.createContext(c)).toBe(0);
    const [vao1, vao2] = vertexArrays;
    for (const twin of [OTHER, ELEMENT]) expect(backend.createBuffer(1, 3, twin)).toBe(0);
    const [other, element] = buffers;
    const upload = vertexArrays[2]!;
    expect(backend.bufferData(1, 3, OTHER, 4, STATIC_DRAW, Uint8Array.of(1, 2, 3, 4))).toBe(0);
    expect(backend.attribPointer(1, 0, 3, 4, UNSIGNED_BYTE, 0, 4, 0)).toBe(0);
    // Another context's work leaves its own VAO bound; the deletes still
    // detach each twin from the VAO that holds it.
    expect(backend.createBuffer(2, 1, OTHER)).toBe(0);
    expect(backend.attribPointer(2, 0, 1, 4, UNSIGNED_BYTE, 0, 4, 0)).toBe(0);
    expect([vao1!.attribs[0]!.buffer, upload.element]).toEqual([other, element]);
    backend.destroyBuffer(1, 3, OTHER);
    backend.destroyBuffer(1, 3, ELEMENT);
    expect([vao1!.attribs[0]!.buffer, upload.element, other!.deleted, element!.deleted]).toEqual([null, null, true, true]);
    expect(vao2!.attribs[0]!.buffer).toBe(buffers[2]);
    // A read copies a region of either twin's store, through
    // COPY_READ_BUFFER; a region past the store is a refusal (EIO).
    expect(backend.createBuffer(1, 4, ELEMENT)).toBe(0);
    expect(backend.bufferData(1, 4, ELEMENT, 5, STATIC_DRAW, Uint8Array.of(9, 8, 7, 6, 5))).toBe(0);
    const out = new Uint8Array(3);
    expect(backend.readBuffer(1, 4, ELEMENT, 1, out)).toBe(0);
    expect(Array.from(out)).toEqual([8, 7, 6]);
    expectPendingRefusal(backend, backend.readBuffer(1, 4, ELEMENT, 3, out));
    expect(backend.readBuffer(1, 4, OTHER, 0, out)).toBe(-ENOENT);
  });

  it("refuses an element twin when the upload VAO cannot be created (-ENOMEM)", () => {
    const { context } = bufferDouble(1);
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createBuffer(1, 3, ELEMENT)).toBe(-ENOMEM);
    expect(backend.bufferData(1, 3, ELEMENT, 1, STATIC_DRAW, null)).toBe(-ENOMEM);
  });

  /** The double, recording the WebGL programs it makes. */
  function programDouble() {
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const inner = context.gl as unknown as Record<string, (...args: unknown[]) => unknown>;
    const programs: DoubleProgram[] = [];
    const gl = new Proxy(inner, {
      get(target, key) {
        if (key === "createProgram") return () => { const p = inner.createProgram!() as DoubleProgram; programs.push(p); return p; };
        return Reflect.get(target, key);
      },
    });
    return { context: { gl: gl as unknown as typeof context.gl, canvas: context.canvas }, programs, inner };
  }
  const VS = "#version 300 es\nlayout(location=2) in highp vec4 _kpos;\nuniform highp vec4 _ku;\n"
    + "uniform highp float _kunused;\nout highp vec4 _kv;\nvoid main() { _kv = _ku; gl_Position = _kpos; }\n";
  const FS = "#version 300 es\nprecision mediump float;\nuniform highp vec4 _kc[2];\nin highp vec4 _kv;\n"
    + "layout(location=0) out highp vec4 _gFragColor;\nvoid main() { _gFragColor = _kv + _kc[1]; }\n";

  it("program_create_compiles_and_links_in_double: glslang judges each stage and the link", () => {
    const { context, programs, inner } = programDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    const getUniformLocation = vi.spyOn(inner, "getUniformLocation");
    expect(backend.createProgram(1, 4, VS, FS, [[2, "_kpos"]], [[0, "_ku"], [1, "_kunused"], [2, "_kc[0]"], [3, "_kc[1]"]]))
      .toBe(0);
    const [program] = programs;
    expect(program).toMatchObject({ linked: true, deleted: false, bindings: new Map([["_kpos", 2]]) });
    // Each uniform resolved once, at creation: the active ones, and
    // nothing for one the linked program does not use.
    expect(getUniformLocation.mock.calls.map(c => c[1])).toEqual(["_ku", "_kunused", "_kc[0]", "_kc[1]"]);
    expect(getUniformLocation.mock.results.map(r => r.value === null)).toEqual([false, true, false, false]);
    getUniformLocation.mockClear();
    // useProgram records the context's program; its draws install it.
    backend.useProgram(1, 4);
    expect((inner as unknown as { currentProgram(): unknown }).currentProgram()).toBeNull();
    expect(getUniformLocation).not.toHaveBeenCalled();
    expect(backend.createProgram(1, 4, VS, FS, [], [])).toBe(-EEXIST);
    // A program not in use is released.
    backend.useProgram(1, 0);
    backend.destroyProgram(1, 4);
    expect(program!.deleted).toBe(true);
    expect(backend.createProgram(1, 4, VS, FS, [[2, "_kpos"]], [])).toBe(0);
    backend.destroyContext(1);
    expect(programs[1]!.deleted).toBe(true);
  });

  it("program_create_sets_feedback_varyings_before_link: captured varyings reach WebGL before linkProgram", () => {
    const INTERLEAVED_ATTRIBS = 0x8c8c, SEPARATE_ATTRIBS = 0x8c8d;
    const { context, programs, inner } = programDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    const tf = vi.spyOn(inner, "transformFeedbackVaryings");
    const link = vi.spyOn(inner, "linkProgram");
    expect(backend.createProgram(1, 4, VS, FS, [[2, "_kpos"]], [], ["gl_Position", "_kv"], SEPARATE_ATTRIBS)).toBe(0);
    expect(tf).toHaveBeenCalledTimes(1);
    expect(tf.mock.calls[0]!.slice(1)).toEqual([["gl_Position", "_kv"], SEPARATE_ATTRIBS]);
    expect(tf.mock.invocationCallOrder[0]!).toBeLessThan(link.mock.invocationCallOrder[0]!);
    expect(programs[0]).toMatchObject({ linked: true, captured: { varyings: ["gl_Position", "_kv"], mode: SEPARATE_ATTRIBS } });
    // A program that captures nothing makes no call.
    tf.mockClear();
    expect(backend.createProgram(1, 5, VS, FS, [], [])).toBe(0);
    expect(backend.createProgram(1, 6, VS, FS, [], [], [], 0)).toBe(0);
    expect(tf).not.toHaveBeenCalled();
    expect(programs[1]!.captured).toEqual({ varyings: [], mode: INTERLEAVED_ATTRIBS });
    // A name the vertex shader does not output fails WebGL's link: the
    // guest driver's linker should have refused it, so it is a refusal.
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      expect(backend.createProgram(1, 7, VS, FS, [], [], ["_kmissing"], INTERLEAVED_ATTRIBS)).toBe(-EPROTO);
      expect(String(logged.mock.calls[0]![0])).toContain("context 1's program 7 (link)");
    } finally {
      logged.mockRestore();
    }
  });

  it("webgl_link_failure_faults_with_eproto: a refused stage or link writes its log and sources", () => {
    const { context, programs } = programDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      // GLSL ES 1.00 is not what the driver emits; an undeclared name; a
      // WebGL-reserved identifier; and stages whose interfaces disagree.
      const es100 = "void main() { gl_Position = vec4(0.0); }\n";
      const undeclared = VS.replace("_kv = _ku;", "_kv = _kmissing;");
      const reserved = VS.replace(/_ku\b/g, "webgl_u");
      // ANGLE's WebGL validation refuses `__` in an identifier; glslang
      // only warns about it.
      const underscores = VS.replace(/_ku\b/g, "_k__u");
      const mismatch = FS.replace("in highp vec4 _kv;", "in highp vec3 _kv;").replace("_kv + _kc[1]", "vec4(_kv, 1.0)");
      for (const [vertex, fragment, what] of [[es100, FS, "vertex compile"], [undeclared, FS, "vertex compile"],
        [reserved, FS, "vertex compile"], [underscores, FS, "vertex compile"], [VS, mismatch, "link"]] as const) {
        logged.mockClear();
        expect(backend.createProgram(1, 5, vertex, fragment, [], [])).toBe(-EPROTO);
        expect(logged).toHaveBeenCalledTimes(1);
        const line = String(logged.mock.calls[0]![0]);
        expect(line).toContain(`context 1's program 5 (${what})`);
        expect(line).toContain(vertex);
        expect(line).toContain(fragment);
      }
      // Nothing of a refused program is kept.
      expect(programs.every(p => p.deleted)).toBe(true);
      expect(backend.createProgram(1, 5, VS, FS, [], [])).toBe(0);
      // A WebGL object that cannot be made is a refusal too, logged the
      // same way. A GL error while the uniforms resolve stays pending for
      // the check the executor makes after every program creation.
      const { context: second, programs: made, inner } = programDouble();
      const other = createWebgl2Backend(second);
      expect(other.createContext(1)).toBe(0);
      const createShader = vi.spyOn(inner, "createShader").mockReturnValueOnce(null);
      for (const what of ["create"]) {
        logged.mockClear();
        expect(other.createProgram(1, 6, VS, FS, [], [[0, "_ku"]])).toBe(-EPROTO);
        expect(logged).toHaveBeenCalledTimes(1);
        const line = String(logged.mock.calls[0]![0]);
        expect(line).toContain(`context 1's program 6 (${what})`);
        expect(line).toContain(VS);
      }
      createShader.mockRestore();
      expect(made.every(p => p.deleted)).toBe(true);
    } finally {
      logged.mockRestore();
    }
  });

  it("program_compile_after_context_loss_is_eio_not_a_refusal: nothing is logged as WebGL's refusal", () => {
    // Slice 4b Task 7: on Chromium the WebGL context was lost during a long
    // dEQP performance case; the next compile then failed with an empty
    // info log and was logged as "WebGL refused ... (vertex compile)",
    // though the emitted shader was valid. A failure once the context is
    // lost is the loss (EIO), which the GPU worker reports itself.
    const { context, programs, inner } = programDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    let lostNow = false;
    const lost = vi.spyOn(inner, "isContextLost").mockImplementation(() => lostNow);
    const compile = vi.spyOn(inner, "compileShader").mockImplementationOnce(() => { lostNow = true; });
    const status = vi.spyOn(inner, "getShaderParameter").mockReturnValueOnce(null);
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      expect(backend.createProgram(1, 7, VS, FS, [], [])).toBe(-EIO);
      expect(logged).not.toHaveBeenCalled();
      expect(programs.every(p => p.deleted)).toBe(true);
    } finally {
      logged.mockRestore();
      status.mockRestore();
      compile.mockRestore();
      lost.mockRestore();
    }
  });

  it("uniform_uploads_set_the_named_program: by type, null locations ignored, the program GL held kept", () => {
    const { context, programs, inner } = programDouble();
    const gl = inner as unknown as { currentProgram(): unknown; getError(): number };
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    const table: [number, string][] = [[0, "_ku"], [1, "_kunused"], [2, "_kc[0]"], [3, "_kc[1]"]];
    expect(backend.createProgram(1, 4, VS, FS, [[2, "_kpos"]], table)).toBe(0);
    expect(backend.createProgram(1, 5, VS, FS, [[2, "_kpos"]], table)).toBe(0);
    backend.useProgram(1, 5);
    const FLOAT = 0x1406, FLOAT_VEC4 = 0x8b52, INT_VEC4 = 0x8b55;
    const words = (v: number[]) => new Uint32Array(new Float32Array(v).buffer);
    // Program 4 is installed for each call, then what GL held again.
    expect(backend.uniform(1, 4, 0, FLOAT_VEC4, 1, words([1, 2, 3, 4]))).toBe(0);
    expect(backend.uniform(1, 4, 2, FLOAT_VEC4, 2, words([5, 6, 7, 8, 9, 10, 11, 12]))).toBe(0);
    // `_kunused` resolved to null: nothing happens, and no error.
    expect(backend.uniform(1, 4, 1, FLOAT, 1, words([13]))).toBe(0);
    expect(gl.getError()).toBe(0);
    expect(programs[0]!.values).toEqual(new Map([
      ["_ku", [1, 2, 3, 4]], ["_kc[0]", [5, 6, 7, 8]], ["_kc[1]", [9, 10, 11, 12]],
    ]));
    expect(programs[1]!.values.size).toBe(0);
    // The context's program is installed by its draws, not by useProgram.
    expect(gl.currentProgram()).toBeNull();
    // The double holds WebGL's type rules: an int call on a vec4 fails,
    // and the refusal stays pending for the executor's run check (ruling
    // G4), which drains it.
    expectPendingRefusal(backend, backend.uniform(1, 4, 0, INT_VEC4, 1, new Uint32Array(4)));
    expect(gl.getError()).toBe(0);
  });

  it("keeps the shared GL context truthful across kgpu contexts", () => {
    // Every kgpu context shares one GL context: a program or vertex array
    // object another context's call left installed is compared against
    // and restored, never assumed to be this context's.
    const { context, programs, inner } = programDouble();
    const gl = inner as unknown as Record<string, (...args: unknown[]) => unknown> & {
      currentProgram(): unknown; getError(): number;
    };
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createContext(2)).toBe(0);
    const table: [number, string][] = [[0, "_ku"]];
    expect(backend.createProgram(1, 4, VS, FS, [[2, "_kpos"]], table)).toBe(0);
    expect(backend.createProgram(2, 4, VS, FS, [[2, "_kpos"]], table)).toBe(0);
    const [pa, pb] = programs;
    backend.useProgram(1, 4);
    backend.useProgram(2, 4);
    const FLOAT_VEC4 = 0x8b52;
    const words = (v: number[]) => new Uint32Array(new Float32Array(v).buffer);
    // Context 1 uses PA, then context 2 PB: whatever GL holds now, context
    // 1's upload must install PA for the call and put back what GL held,
    // with no error left for anyone.
    expect(backend.uniform(2, 4, 0, FLOAT_VEC4, 1, words([9, 9, 9, 9]))).toBe(0);
    expect(backend.uniform(1, 4, 0, FLOAT_VEC4, 1, words([1, 2, 3, 4]))).toBe(0);
    expect(pa!.values.get("_ku")).toEqual([1, 2, 3, 4]);
    expect(pb!.values.get("_ku")).toEqual([9, 9, 9, 9]);
    expect(gl.currentProgram()).toBeNull();
    expect(gl.getError()).toBe(0);
  });

  it("draws with each context's own state in the GL context they share", () => {
    // Every kgpu context shares the GL context: each draw installs its own
    // program, vertex array object, current values, target and state, and
    // an element twin lives in the context's own vertex array object.
    const { context, programs, inner } = programDouble();
    const gl = inner as unknown as { getError(): number; currentProgram(): unknown; draws(): { rasterized: boolean }[] };
    const backend = createWebgl2Backend(context);
    const PASS_VS = "#version 300 es\nlayout(location=0) in highp vec4 _ka_pos;\nvoid main() { (gl_Position = _ka_pos); }\n";
    const UNIFORM_FS = "#version 300 es\nprecision mediump float;\nuniform mediump vec4 _ku_color;\n"
      + "layout(location=0) out highp vec4 _gFragColor;\nvoid main() { (_gFragColor = _ku_color); }\n";
    const FLOAT_VEC4 = 0x8b52, FLOAT = 0x1406, TRIANGLES = 4, USHORT = 0x1403, STATIC = 0x88e4;
    const words = (v: number[]) => new Uint32Array(new Float32Array(v).buffer);
    const bytes = (v: number[], type: "f" | "s") =>
      new Uint8Array((type === "f" ? new Float32Array(v) : new Uint16Array(v)).buffer);
    // A full-surface triangle pair in buffer 1, its indices in buffer 2.
    const quad = bytes([-1, -1, 0, 1, 3, -1, 0, 1, -1, 3, 0, 1], "f");
    for (const [c, color] of [[1, [1, 0, 0, 1]], [2, [0, 0, 1, 1]]] as const) {
      expect(backend.createContext(c)).toBe(0);
      expect(backend.createSurface(c, 1, 4, 4, 0, 0, false)).toBe(0);
      backend.bindSurface(c, 1);
      backend.viewport(c, 0, 0, 4, 4);
      expect(backend.createProgram(c, 5, PASS_VS, UNIFORM_FS, [[0, "_ka_pos"]], [[0, "_ku_color"]])).toBe(0);
      backend.useProgram(c, 5);
      expect(backend.uniform(c, 5, 0, FLOAT_VEC4, 1, words([...color]))).toBe(0);
      expect(backend.createBuffer(c, 1, 0)).toBe(0);
      expect(backend.bufferData(c, 1, 0, quad.length, STATIC, quad)).toBe(0);
      expect(backend.attribPointer(c, 0, 1, 4, FLOAT, 0, 0, 0)).toBe(0);
      backend.attribEnable(c, 0, 1);
    }
    const pixel = (c: number) => {
      const out = new Uint8Array(4 * 4 * 4);
      expect(backend.readPixels(c, 0, 0, 4, 4, out)).toBe(0);
      return Array.from(out.subarray(0, 4));
    };
    expect(backend.draw(1, TRIANGLES, 0, 3)).toBe(0);
    expect(backend.draw(2, TRIANGLES, 0, 3)).toBe(0);
    expect(pixel(1)).toEqual([255, 0, 0, 255]);
    expect(pixel(2)).toEqual([0, 0, 255, 255]);
    expect(gl.currentProgram()).toBe(programs[1]);
    // Context 1 again, indexed: its program, its VAO, its element twin.
    expect(backend.createBuffer(1, 2, 1)).toBe(0);
    const indices = bytes([0, 1, 2], "s");
    expect(backend.bufferData(1, 2, 1, indices.length, STATIC, indices)).toBe(0);
    expect(backend.uniform(1, 5, 0, FLOAT_VEC4, 1, words([0, 1, 0, 1]))).toBe(0);
    expect(backend.drawIndexed(1, TRIANGLES, 3, USHORT, 2, 0)).toBe(0);
    expect(pixel(1)).toEqual([0, 255, 0, 255]);
    expect(gl.currentProgram()).toBe(programs[0]);
    expect(gl.draws().every(d => d.rasterized)).toBe(true);
    expect(gl.getError()).toBe(0);
    // Destroying the element twin detaches it from context 1's own VAO
    // (ES 3.0 deletion detaches only from the bound one): with that VAO
    // bound by a draw, GL has no element buffer left to draw from.
    backend.destroyBuffer(1, 2, 1);
    expect(backend.drawIndexed(1, TRIANGLES, 3, USHORT, 2, 0)).toBe(-ENOENT);
    expect(backend.draw(1, TRIANGLES, 0, 3)).toBe(0);
    (inner as unknown as { drawElements(m: number, c: number, t: number, o: number): void }).drawElements(TRIANGLES, 3, USHORT, 0);
    expect(gl.getError()).toBe(0x0502);
  });

  it("encodes a draw state as its exact wire words", () => {
    // encodeDrawState inverts decodeDrawState bit for bit, floats included
    // (-0 and 0 differ), so the backend's fixed-state key is exact.
    const words = new Uint32Array(31).map((_, i) => (i * 0x9e3779b9) >>> 0);
    const floats = new Float32Array(words.buffer);
    for (const i of [7, 8, 9, 10, 12, 13, 27, 28, 29, 30]) floats[i] = i === 27 ? -0 : i / 64;
    const out = new Uint32Array(33);
    encodeDrawState(decodeDrawState(words), out, 2);
    expect(Array.from(out.subarray(2))).toEqual(Array.from(words));
  });

  it("applies the fixed-function state again only when its words change", () => {
    const { context, inner } = programDouble();
    const offsets: unknown[][] = [];
    const polygonOffset = inner.polygonOffset!.bind(inner);
    inner.polygonOffset = (...args: unknown[]) => { offsets.push(args); return polygonOffset(...args); };
    const backend = createWebgl2Backend(context);
    const PASS_VS = "#version 300 es\nlayout(location=0) in highp vec4 _ka_pos;\nvoid main() { (gl_Position = _ka_pos); }\n";
    const FS0 = "#version 300 es\nprecision mediump float;\nlayout(location=0) out highp vec4 _gFragColor;\n"
      + "void main() { (_gFragColor = vec4(1.0)); }\n";
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 4, 4, 0, 0, false)).toBe(0);
    backend.bindSurface(1, 1);
    expect(backend.createProgram(1, 5, PASS_VS, FS0, [[0, "_ka_pos"]], [])).toBe(0);
    backend.useProgram(1, 5);
    const quad = new Uint8Array(new Float32Array([-1, -1, 0, 1, 3, -1, 0, 1, -1, 3, 0, 1]).buffer);
    expect(backend.createBuffer(1, 1, 0)).toBe(0);
    expect(backend.bufferData(1, 1, 0, quad.length, 0x88e4, quad)).toBe(0);
    expect(backend.attribPointer(1, 0, 1, 4, 0x1406, 0, 0, 0)).toBe(0);
    backend.attribEnable(1, 0, 1);
    expect(backend.draw(1, 4, 0, 3)).toBe(0);
    expect(backend.draw(1, 4, 0, 3)).toBe(0);
    expect(offsets).toEqual([[0, 0]]);
    // Only the sign of a zero differs: other words, so applied again.
    backend.drawState(1, { ...INITIAL_DRAW_STATE, polygonOffset: [-0, 0] });
    expect(backend.draw(1, 4, 0, 3)).toBe(0);
    backend.drawState(1, { ...INITIAL_DRAW_STATE, polygonOffset: [2, 1] });
    expect(backend.draw(1, 4, 0, 3)).toBe(0);
    expect(backend.draw(1, 4, 0, 3)).toBe(0);
    expect(offsets).toEqual([[0, 0], [-0, 0], [2, 1]]);
  });

  it("uniform_blocks_read_the_points_the_executor_binds: block i reads point i, and draws see the range", () => {
    // Blocks named in the guest driver's order, which differs from the
    // order WebGL indexes them in: block i must read point i all the same.
    const BLOCK_VS = "#version 300 es\nlayout(location=0) in highp vec4 _ka_pos;\n"
      + "layout(std140) uniform _kB { highp vec4 _kx; highp vec4 _ky; };\n"
      + "void main() { gl_Position = _ka_pos + _kx + _ky; }\n";
    const BLOCK_FS = "#version 300 es\nprecision mediump float;\n"
      + "layout(std140) uniform _kA { highp vec4 _kz; } _ka[2];\n"
      + "layout(location=0) out highp vec4 _gFragColor;\nvoid main() { _gFragColor = _ka[0]._kz + _ka[1]._kz; }\n";
    const { context, programs, inner } = programDouble();
    const gl = inner as unknown as {
      uniformBufferBinding(index: number): { offset: number; size: number } | null;
      getError(): number;
    };
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 4, 4, 0, 0, false)).toBe(0);
    backend.bindSurface(1, 1);
    const blocks = ["_kA[1]", "_kB", "_kA[0]"];
    expect(backend.createProgram(1, 5, BLOCK_VS, BLOCK_FS, [[0, "_ka_pos"]], [], [], 0, blocks)).toBe(0);
    const program = programs[0]!;
    for (const [i, name] of blocks.entries()) expect(program.blocks.find(b => b.name === name)?.binding).toBe(i);
    backend.useProgram(1, 5);
    const quad = new Uint8Array(new Float32Array([-1, -1, 0, 1, 3, -1, 0, 1, -1, 3, 0, 1]).buffer);
    expect(backend.createBuffer(1, 1, 0)).toBe(0);
    expect(backend.bufferData(1, 1, 0, quad.length, 0x88e4, quad)).toBe(0);
    expect(backend.attribPointer(1, 0, 1, 4, 0x1406, 0, 0, 0)).toBe(0);
    backend.attribEnable(1, 0, 1);
    expect(backend.createBuffer(1, 2, 0)).toBe(0);
    expect(backend.bufferData(1, 2, 0, 1024, 0x88e4, null)).toBe(0);
    // With no buffer at the blocks' points WebGL refuses the draw.
    expect(backend.draw(1, 4, 0, 3)).toBe(0);
    expect(gl.getError()).toBe(0x0502);
    expect(backend.uniformBuffer(1, 0, 2, 0, 16)).toBe(0);
    expect(backend.uniformBuffer(1, 1, 2, 256, 32)).toBe(0);
    expect(backend.uniformBuffer(1, 2, 2, 512, 16)).toBe(0);
    expect(gl.uniformBufferBinding(1)).toMatchObject({ offset: 256, size: 32 });
    expect(backend.draw(1, 4, 0, 3)).toBe(0);
    expect(gl.getError()).toBe(0);
    for (const point of [0, 1, 2]) expect(backend.uniformBuffer(1, point, 0, 0, 0)).toBe(0);
    expect(gl.uniformBufferBinding(1)).toBeNull();
    // Unbinding a point the backend never bound calls nothing; an unknown
    // buffer is no binding.
    expect(backend.uniformBuffer(1, 3, 0, 0, 0)).toBe(0);
    expect(backend.uniformBuffer(1, 3, 9, 0, 16)).toBe(-ENOENT);
    // A point still bound when the run ends is released with the rest.
    expect(backend.uniformBuffer(1, 2, 2, 0, 16)).toBe(0);
    backend.releaseBindings();
    expect(gl.uniformBufferBinding(2)).toBeNull();
    expect(gl.getError()).toBe(0);
    // A block the platform finds no active block for is a refusal: the
    // guest driver reflected it.
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      expect(backend.createProgram(1, 6, BLOCK_VS, BLOCK_FS, [], [], [], 0, ["_kB", "_kMissing"])).toBe(-EPROTO);
      expect(String(logged.mock.calls[0]![0])).toContain("context 1's program 6 (uniform blocks)");
    } finally {
      logged.mockRestore();
    }
    expect(programs[1]!.deleted).toBe(true);
  });

  it("models WebGL 2's deletion of the program in use", () => {
    // WebGL 2 follows ES 3.0 §2.12.3: a deleted program in use stays
    // installed until useProgram changes it.
    const { context, programs, inner } = programDouble();
    const gl = inner as unknown as Record<string, (...args: unknown[]) => unknown> & { currentProgram(): unknown };
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createProgram(1, 4, VS, FS, [[2, "_kpos"]], [])).toBe(0);
    const program = programs[0];
    gl.useProgram!(program);
    expect(gl.currentProgram()).toBe(program);
    gl.deleteProgram!(program);
    expect(gl.currentProgram()).toBe(program);
    gl.useProgram!(null);
    expect(gl.currentProgram()).toBeNull();
  });

  it("disabled_array_uses_current_value: enables are VAO state, current values the context's", () => {
    const { context, vertexArrays } = bufferDouble();
    const gl = context.gl as unknown as { getVertexAttrib(index: number, pname: number): Float32Array };
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    const [vao] = vertexArrays;
    backend.attribEnable(1, 3, 1);
    expect(vao!.attribs[3]!.enabled).toBe(true);
    backend.attribEnable(1, 3, 0);
    backend.attribCurrent(1, 3, 0.25, 0.5, -2, 1);
    expect(vao!.attribs[3]!.enabled).toBe(false);
    expect(Array.from(gl.getVertexAttrib(3, CURRENT_VERTEX_ATTRIB))).toEqual([0.25, 0.5, -2, 1]);
  });

  it("models WebGL 2's vertex array rules", () => {
    const { context, buffers, vertexArrays } = bufferDouble();
    const gl = context.gl as unknown as Record<string, (...args: unknown[]) => unknown> & { getError(): number };
    const ARRAY = 0x8892, ELEMENT_ARRAY = 0x8893, COPY_READ = 0x8f36, FIXED = 0x140c;
    const INVALID_ENUM = 0x0500, INVALID_VALUE = 0x0501, INVALID_OPERATION = 0x0502;
    const array = gl.createBuffer!(), indices = gl.createBuffer!();
    const vao = gl.createVertexArray!();
    // No ARRAY_BUFFER: a nonzero offset is refused.
    gl.vertexAttribPointer!(0, 4, FLOAT, false, 0, 4);
    expect(gl.getError()).toBe(INVALID_OPERATION);
    gl.bindBuffer!(ARRAY, array);
    for (const [args, error] of [
      [[16, 4, FLOAT, false, 0, 0], INVALID_VALUE], [[0, 5, FLOAT, false, 0, 0], INVALID_VALUE],
      [[0, 4, FIXED, false, 0, 0], INVALID_ENUM], [[0, 1, UNSIGNED_BYTE, false, 256, 0], INVALID_VALUE],
      [[0, 4, FLOAT, false, 6, 0], INVALID_OPERATION], [[0, 4, FLOAT, false, 0, 2], INVALID_OPERATION],
      [[0, 1, UNSIGNED_BYTE, false, 255, 3], 0],
    ] as [unknown[], number][]) {
      gl.vertexAttribPointer!(...args);
      expect(gl.getError()).toBe(error);
    }
    // ELEMENT_ARRAY_BUFFER is VAO state; ARRAY_BUFFER is not.
    gl.bindVertexArray!(vao);
    gl.bindBuffer!(ELEMENT_ARRAY, indices);
    gl.bindVertexArray!(null);
    expect([vertexArrays[0]!.element, buffers[1]!.type]).toEqual([indices, "element"]);
    gl.bindVertexArray!(vao);
    gl.vertexAttribPointer!(1, 2, FLOAT, false, 0, 0);
    expect(vertexArrays[0]!.attribs[1]!.buffer).toBe(array);
    // getBufferSubData reads within the store only.
    gl.bufferData!(ARRAY, Uint8Array.of(1, 2, 3), STATIC_DRAW);
    gl.bindBuffer!(COPY_READ, array);
    const out = new Uint8Array(2);
    gl.getBufferSubData!(COPY_READ, 1, out);
    expect([Array.from(out), gl.getError()]).toEqual([[2, 3], 0]);
    gl.getBufferSubData!(COPY_READ, 2, out);
    expect(gl.getError()).toBe(INVALID_VALUE);
  });

  it("models WebGL 2's buffer types as §5.1 gives them", () => {
    const { context, buffers } = bufferDouble();
    const gl = context.gl as unknown as {
      createBuffer(): unknown; bindBuffer(target: number, buffer: unknown): void; getError(): number;
    };
    const ARRAY = 0x8892, ELEMENT = 0x8893, COPY_READ = 0x8f36, COPY_WRITE = 0x8f37, INVALID_OPERATION = 0x0502;
    const [copied, element, array] = [gl.createBuffer(), gl.createBuffer(), gl.createBuffer()];
    gl.bindBuffer(COPY_READ, copied);
    expect(buffers[0]!.type).toBe("other");
    gl.bindBuffer(ELEMENT, copied);
    expect(gl.getError()).toBe(INVALID_OPERATION);
    gl.bindBuffer(ELEMENT, element);
    gl.bindBuffer(COPY_WRITE, element);
    gl.bindBuffer(COPY_READ, element);
    expect([buffers[1]!.type, gl.getError()]).toEqual(["element", 0]);
    gl.bindBuffer(ARRAY, element);
    expect(gl.getError()).toBe(INVALID_OPERATION);
    gl.bindBuffer(ARRAY, array);
    gl.bindBuffer(COPY_WRITE, array);
    expect([buffers[2]!.type, gl.getError()]).toEqual(["other", 0]);
  });

  it("releases every surface of a destroyed context, and only its own", () => {
    const { context, deleted } = recordedDouble();
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createContext(2)).toBe(0);
    for (const name of [1, 2, 3]) expect(backend.createSurface(1, name, 1, 1, 0, 0, false)).toBe(0);
    expect(backend.createSurface(2, 1, 1, 1, 0, 0, false)).toBe(0);
    backend.bindSurface(2, 1);
    backend.destroyContext(1);
    expect(deleted).toHaveLength(3);
    expect(read(backend, 1, 1, 1).status).toBe(-ENOENT);
    expect(read(backend, 2, 1, 1).status).toBe(0);
    // The id may be accepted again, with no surfaces.
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 1, 1, 0, 0, false)).toBe(0);
  });
});

describe("WebGL 2 backend error checks (ruling G4)", () => {
  const TEXTURE_2D = 0x0de1, MIN_FILTER = 0x2801, NEAREST = 0x2600, WRAP_S = 0x2802, INVALID_ENUM = 0x0500;

  it("check_each_call_reports_at_the_call: the flag is kept for the next drain", () => {
    const backend = createWebgl2Backend(createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0], undefined,
      { checkEachCall: true });
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(backend.textureParam(1, 5, MIN_FILTER, NEAREST)).toBe(0);
    // A refused call answers -EPROTO at once, and its flag waits for the
    // executor's drain, which then finds the GL context clear.
    expect(backend.textureParam(1, 5, WRAP_S, NEAREST)).toBe(-EPROTO);
    expect(backend.getError()).toBe(INVALID_ENUM);
    expect(backend.getError()).toBe(0);
  });

  it("release_bindings_unbinds_what_the_cache_names", () => {
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const gl = context.gl as unknown as { callLog(): string[] };
    const backend = createWebgl2Backend(context);
    expect(backend.createContext(1)).toBe(0);
    expect(backend.createSurface(1, 1, 4, 4, 0, 0, false)).toBe(0);
    expect(backend.createTexture(1, 5, TEXTURE_2D)).toBe(0);
    expect(backend.textureParam(1, 5, MIN_FILTER, NEAREST)).toBe(0);
    const before = gl.callLog().length;
    backend.releaseBindings();
    expect(gl.callLog().slice(before)).toEqual(
      ["activeTexture", "bindTexture", "activeTexture", "bindFramebuffer", "bindRenderbuffer"]);
    // Nothing is bound now, so a second release makes no call, and the
    // next use binds again.
    backend.releaseBindings();
    expect(gl.callLog().length).toBe(before + 5);
    expect(backend.textureParam(1, 5, MIN_FILTER, NEAREST)).toBe(0);
    expect(gl.callLog().slice(before + 5)).toEqual(["bindTexture", "texParameteri"]);
    expect(backend.getError()).toBe(0);
  });
});

describe("Task 3 review fixes", () => {
  const nullShell = async (exports: Record<string, unknown>, lost = false) => {
    const { GpuShell, SHELL_INTERFACE_VERSION } = await import("../src/kgpu/gpu-worker");
    const { createNullBackend } = await import("../src/kgpu/null-backend");
    const backend = { ...createNullBackend(), isLost: () => lost };
    const failures: unknown[] = [];
    const shell = new GpuShell({
      type: "kandelo.kgpu.worker-init.v1", groupMemory: new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }),
      submissions: ByteRing.create().buffer, completions: ByteRing.create().buffer, port: new MessageChannel().port1,
      renderer: "null",
    } as GpuWorkerInit, backend, new WebAssembly.Memory({ initial: 1 }), error => failures.push(error));
    let next = 16;
    shell.attach({
      ge_version: () => 2, ge_interface: () => SHELL_INTERFACE_VERSION, ge_alloc: (n: number) => { const at = next; next += n; return at; },
      ge_handle: () => 0, ge_poll: () => 0, ge_pending: () => 0, ...exports,
    } as never);
    return { shell, failures };
  };

  it("ge_flush_device_fault_fails_the_worker (M3)", async () => {
    // Wasm answers i32, so GE_DEVICE_FAULT (u32::MAX) arrives as -1.
    const { shell, failures } = await nullShell({ ge_flush: () => -1 });
    shell.pump();
    expect(failures.map(String)).toEqual(["Error: kgpu device work refused a WebGL call"]);
  });

  it("asks to be woken when its last poll overfills the completion ring", async () => {
    // Nothing else would deliver what is left: an idle host rings no more.
    const TOTAL = 30 * 64;
    let left = TOTAL;
    const { shell, failures } = await nullShell({
      ge_alloc: () => 16, ge_flush: () => 0,
      ge_poll: (_out: number, cap: number) => {
        const n = Math.min(left, cap / KGPU_COMPLETION_SIZE);
        left -= n;
        return n * KGPU_COMPLETION_SIZE;
      },
    });
    const completions = new ByteRing(shell.init.completions), out = new Uint8Array(KGPU_COMPLETION_SIZE);
    let taken = 0;
    const take = () => { while (completions.pop(out) > 0) taken++; };
    shell.pump();
    take();
    expect(taken).toBeLessThan(TOTAL);
    expect(completions.wakeProducer()).toBe(true);
    shell.message(null);
    take();
    expect(taken).toBe(TOTAL);
    expect(completions.wakeProducer()).toBe(false);
    expect(failures).toEqual([]);
  });

  it("a device fault on a lost renderer reports the loss (slice 7 J5)", async () => {
    // A WebGL call made after the context was lost fails its error check
    // like a refused call; the worker names the loss that caused it.
    const { shell, failures } = await nullShell({ ge_flush: () => -1 }, true);
    shell.pump();
    expect(failures.map(String)).toEqual(["Error: WebGL context lost"]);
  });

  it("check_each_call_drains_to_a_device_fault (M4)", () => {
    // A renderer that keeps answering errors: the wrapper reads one flag
    // past the executor's 16, so its drain faults the device, and leaves
    // none in GL for the next owner.
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const inner = context.gl as unknown as Record<string, unknown>;
    let flooding = false, reads = 0;
    const gl = new Proxy(inner, {
      get: (target, key) => key === "getError"
        ? () => { if (flooding && reads < 40) { reads++; return 0x0502; } return 0; }
        : Reflect.get(target, key),
    });
    const backend = createWebgl2Backend({ ...context, gl } as never, undefined, { checkEachCall: true });
    expect(backend.createContext(1)).toBe(0);
    flooding = true;
    expect(backend.createTexture(1, 5, 0x0de1)).toBe(-EPROTO);
    expect(reads).toBe(17);
    let drained = 0;
    for (; drained < 17 && backend.getError() !== 0; drained++);
    expect(drained).toBe(17);
  });

  it("check_each_call_keeps_one_flag_per_error (Task 4 review M3)", () => {
    // Seventeen refused calls of one run, each raising INVALID_OPERATION:
    // GL holds that flag once, so normal mode's drain reads one flag and
    // faults the context. checkEachCall must queue the same, not 17 that
    // would fault the device instead.
    const context = createWebGL2Context() as Parameters<typeof createWebgl2Backend>[0];
    const inner = context.gl as unknown as Record<string, unknown>;
    let pending = false;
    const gl = new Proxy(inner, {
      get: (target, key) => key === "getError"
        ? () => { if (pending) { pending = false; return 0x0502; } return 0; }
        : Reflect.get(target, key),
    });
    const backend = createWebgl2Backend({ ...context, gl } as never, undefined, { checkEachCall: true });
    expect(backend.createContext(1)).toBe(0);
    for (let i = 0; i < 17; i++) {
      pending = true;
      expect(backend.createTexture(1, 10 + i, 0x0de1)).toBe(-EPROTO);
    }
    expect(backend.getError()).toBe(0x0502);
    expect(backend.getError()).toBe(0);
  });

  it("fresh_check_refuses_a_resolved_copy_that_differs (M8)", async () => {
    const { assertGpuExecutorFreshness } = await import("./support/kgpu-executor-freshness");
    const { mkdtempSync, mkdirSync, writeFileSync, rmSync } = await import("node:fs");
    const { join } = await import("node:path");
    const { tmpdir } = await import("node:os");
    const root = mkdtempSync(join(tmpdir(), "kgpu-fresh-"));
    try {
      mkdirSync(join(root, "local-binaries"));
      writeFileSync(join(root, "local-binaries/kandelo_gpu_executor32.wasm"), "fresh");
      const resolved = join(root, "projected.wasm");
      writeFileSync(resolved, "stale");
      expect(() => assertGpuExecutorFreshness(root, { verify: () => {}, resolved: () => resolved }))
        .toThrow(/projected\.wasm, the executor Node loads, differs from the freshly built/);
      expect(() => assertGpuExecutorFreshness(root, { verify: () => { throw Error("stale"); }, resolved: () => resolved }))
        .toThrow(/is missing or stale for this source tree/);
      writeFileSync(resolved, "fresh");
      expect(() => assertGpuExecutorFreshness(root, { verify: () => {}, resolved: () => resolved })).not.toThrow();
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("GPU worker handshake (Task 2 review M4)", () => {
  it("stale_executor_fails_naming_its_interface", async () => {
    const { GpuShell, SHELL_INTERFACE_VERSION } = await import("../src/kgpu/gpu-worker");
    const { createNullBackend } = await import("../src/kgpu/null-backend");
    const shell = new GpuShell({
      type: "kandelo.kgpu.worker-init.v1", groupMemory: new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }),
      submissions: ByteRing.create().buffer, completions: ByteRing.create().buffer, port: new MessageChannel().port1,
      renderer: "null",
    } as GpuWorkerInit, createNullBackend(), new WebAssembly.Memory({ initial: 1 }), () => {});
    // The same kgpu protocol, but an executor from before the shell
    // interface had a version (slice 5 Task 2), and one of another version.
    expect(() => shell.attach({ ge_version: () => 2 } as never)).toThrow(new RegExp(`shell interface none, expected ${SHELL_INTERFACE_VERSION}: a stale`));
    expect(() => shell.attach({ ge_version: () => 2, ge_interface: () => 2 } as never)).toThrow(new RegExp(`shell interface 2, expected ${SHELL_INTERFACE_VERSION}`));
  });
});
