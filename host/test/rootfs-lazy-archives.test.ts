import { describe, it, expect, vi } from "vitest";
import { StorageMemoryBudget } from "../src/vfs/storage-memory-budget";
import {
  buildRootfsResolution,
  DeferredFetchSignal,
  waitForDeferredFetch,
  type ResolutionKernel,
  type ResolutionSink,
  type ResolveBytes,
} from "../src/vfs/rootfs-lazy-archives";
import { MAX_RESOLVED_STORE_IO_BYTES } from "../src/vfs/resolved-store";

/**
 * The host half of deferred-resource resolution: resolve an address the kernel
 * names, hand every byte to the kernel, and report how the transfer ended.
 * Checking the bytes is a separate concern, run in the kernel's own background
 * steps; it is tested in `runtime-core::resolved`.
 */

/** A kernel that records the calls a resolution makes. Each call is a kernel
 * entry on a later task, as on the kernel Worker; tasks run only when the
 * test says so. */
function recordingKernel() {
  const calls: string[] = [];
  const queue: Array<() => void> = [];
  const results = { data: 0 };
  const entry = (call: string, result: () => number) => new Promise<number>((resolve) => {
    queue.push(() => { calls.push(call); resolve(result()); });
  });
  const kernel: ResolutionKernel = {
    resolveData: (request, bytes) => entry(`data ${request} ${bytes.byteLength}`, () => results.data),
    resolveRestart: (request) => entry(`restart ${request}`, () => 0),
    resolveEnd: (request, status) => entry(`end ${request} ${status}`, () => 0),
  };
  /** Run the queued tasks one at a time, letting promises settle between. */
  const runTasks = async () => {
    for (let idle = 0; idle < 3;) {
      await flush();
      const work = queue.shift();
      if (work === undefined) { idle++; continue; }
      idle = 0;
      work();
    }
  };
  return { kernel, calls, queue, results, runTasks };
}

/** A resolution whose transfer the test completes. */
function gatedResolve() {
  const calls: Array<{ uri: string; size: number; reload: boolean; signal: AbortSignal }> = [];
  let sink!: ResolutionSink;
  let resolve!: (length: number) => void;
  let reject!: (error: unknown) => void;
  let begin!: () => void;
  const started = new Promise<void>((ready) => { begin = ready; });
  const resolveBytes: ResolveBytes = (uri, size, reload, transferSink, _progress, signal) => {
    calls.push({ uri, size, reload, signal });
    sink = transferSink;
    const transfer = new Promise<number>((done, failed) => { resolve = done; reject = failed; });
    begin();
    return transfer;
  };
  return {
    resolveBytes,
    calls,
    started,
    /** Deliver bytes through the sink, then complete (or fail, if the sink threw). */
    finish: async (write: (sink: ResolutionSink) => Promise<number> | number) => {
      try { resolve(await write(sink)); } catch (error) { reject(error); throw error; }
    },
    fail: (error: unknown) => reject(error),
  };
}

function flush(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

describe("deferred resource resolution", () => {
  it("hands a giant chunk to the kernel one store-sized piece per kernel entry, then ends it", async () => {
    const { kernel, calls, queue, runTasks } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution, inFlight } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    expect(resolution.resolve(7, "kandelo-asset:a", 3 * MAX_RESOLVED_STORE_IO_BYTES, false)).toBe(0);
    expect(transfer.calls[0]).toMatchObject({ uri: "kandelo-asset:a", size: 3 * MAX_RESOLVED_STORE_IO_BYTES, reload: false });
    expect(inFlight()).toBe(true);
    await transfer.started;
    const done = transfer.finish(async (sink) => {
      // Before any bytes there is nothing to restart.
      await sink.reset();
      // One large network chunk: the kernel receives it in store-sized pieces.
      await sink.write(new Uint8Array(2 * MAX_RESOLVED_STORE_IO_BYTES + 5));
      return 2 * MAX_RESOLVED_STORE_IO_BYTES + 5;
    });
    await flush();
    expect(calls).toEqual([]);
    // Each piece is its own kernel entry, on its own task.
    for (const expected of [MAX_RESOLVED_STORE_IO_BYTES, MAX_RESOLVED_STORE_IO_BYTES, 5]) {
      expect(queue).toHaveLength(1);
      queue.shift()!();
      await flush();
      expect(calls.filter((call) => call.startsWith("data")).at(-1)).toBe(`data 7 ${expected}`);
    }
    await done;
    await flush();
    expect(inFlight(), "in flight until the kernel takes the outcome").toBe(true);
    await runTasks();
    expect(calls).toEqual([
      `data 7 ${MAX_RESOLVED_STORE_IO_BYTES}`,
      `data 7 ${MAX_RESOLVED_STORE_IO_BYTES}`,
      "data 7 5",
      "end 7 0",
    ]);
    expect(inFlight()).toBe(false);
  });

  it("ends a failed transfer with its errno", async () => {
    const { kernel, calls, runTasks } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution, inFlight } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    resolution.resolve(3, "a", 10, true);
    expect(transfer.calls[0]!.reload).toBe(true);
    await transfer.started;
    transfer.fail(Object.assign(new Error("stalled"), { name: "TimeoutError" }));
    await runTasks();
    expect(calls).toEqual(["end 3 -110"]);
    expect(inFlight()).toBe(false);
  });

  it("restarts the kernel's count when a transfer starts over after handing over bytes", async () => {
    const { kernel, calls, runTasks } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    resolution.resolve(9, "a", 3, false);
    await transfer.started;
    const done = transfer.finish(async (sink) => {
      await sink.write(new Uint8Array(3));
      await sink.reset();
      await sink.write(new Uint8Array(2));
      return 2;
    });
    await runTasks();
    await done;
    await runTasks();
    expect(calls).toEqual(["data 9 3", "restart 9", "data 9 2", "end 9 0"]);
  });

  it("stops a transfer the kernel refused without ending it a second time", async () => {
    const { kernel, calls, results, runTasks } = recordingKernel();
    results.data = -27;
    const transfer = gatedResolve();
    const { resolution, inFlight } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    resolution.resolve(4, "a", 1, false);
    await transfer.started;
    const done = transfer.finish(async (sink) => { await sink.write(new Uint8Array(2)); return 2; });
    const refused = expect(done).rejects.toThrow();
    await runTasks();
    await refused;
    await flush();
    expect(calls).toEqual(["data 4 2"]);
    expect(inFlight()).toBe(false);
  });

  it("aborts a cancelled transfer and ignores its late completion", async () => {
    const { kernel, calls } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution, inFlight, dispose } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    resolution.resolve(5, "a", 1, false);
    await transfer.started;
    resolution.cancel(5);
    expect(transfer.calls[0]!.signal.aborted).toBe(true);
    expect(inFlight()).toBe(false);
    await transfer.finish(() => 1);
    await flush();
    expect(calls, "the kernel cancelled it, so it hears nothing more").toEqual([]);
    dispose();
    expect(resolution.resolve(6, "b", 1, false)).toBe(-5);
  });

  it("stops handing over bytes once a transfer is aborted between pieces", async () => {
    const { kernel, calls, queue } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    resolution.resolve(8, "a", 2 * MAX_RESOLVED_STORE_IO_BYTES, false);
    await transfer.started;
    const done = transfer.finish(async (sink) => {
      await sink.write(new Uint8Array(2 * MAX_RESOLVED_STORE_IO_BYTES));
      return 2 * MAX_RESOLVED_STORE_IO_BYTES;
    }).catch(() => undefined);
    await flush();
    queue.shift()!();
    resolution.cancel(8);
    await done;
    expect(calls).toEqual([`data 8 ${MAX_RESOLVED_STORE_IO_BYTES}`]);
    expect(queue, "no further piece is handed over").toEqual([]);
  });

  it("ends every in-flight resolution in the kernel when the transport closes", async () => {
    // A closing transport aborts its transfers. The kernel must hear that each
    // one ended, or a reader waiting on it keeps getting EAGAIN until its own
    // backstop expires, which outlasts a machine's graceful shutdown.
    const { kernel, calls, runTasks } = recordingKernel();
    const { resolution, inFlight, dispose } = buildRootfsResolution(
      (_uri, _size, _reload, _sink, _progress, signal) => new Promise<number>((_resolve, reject) => {
        signal.addEventListener("abort", () => reject(signal.reason), { once: true });
      }),
      () => kernel,
    );
    expect(resolution.resolve(1, "stalled", 8, false)).toBe(0);
    expect(resolution.resolve(2, "also-stalled", 8, false)).toBe(0);
    resolution.cancel(2);
    expect(inFlight()).toBe(true);
    dispose();
    await runTasks();
    // The kernel cancelled request 2 itself, so only request 1 is ended here.
    expect(calls).toEqual(["end 1 -5"]);
    expect(inFlight()).toBe(false);
  });

  it("refuses an empty address or a request already in flight", () => {
    const { kernel } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    expect(resolution.resolve(1, "", 1, false)).toBe(-5);
    expect(resolution.resolve(2, "a", 1, false)).toBe(0);
    expect(resolution.resolve(2, "a", 1, false)).toBe(-5);
  });

  it("reports progress per transfer and makes a kernel rejection visible", async () => {
    const { kernel, runTasks } = recordingKernel();
    const transfer = gatedResolve();
    const events: Array<{ status: string; error?: string }> = [];
    const { resolution } = buildRootfsResolution(transfer.resolveBytes, () => kernel, (event) => events.push(event));
    resolution.resolve(1, "asset", 3, false);
    await transfer.started;
    const done = transfer.finish(async (sink) => { await sink.write(new Uint8Array(3)); return 3; });
    await runTasks();
    await done;
    await flush();
    resolution.rejected("asset");
    expect(events.map((event) => event.status)).toEqual(["started", "complete", "error"]);
    expect(events.at(-1)!.error).toMatch(/size or SHA-256 mismatch/);
  });
});

describe("deferred resolution settlement", () => {
  it("reclaims timed waiters without accumulating promise reactions on a pending settlement", async () => {
    vi.useFakeTimers();
    const budget = new StorageMemoryBudget(32 * 1024);
    const settlement = new DeferredFetchSignal(budget);
    try {
      const signal = settlement.promise;
      const baseline = budget.used;
      const reactions = vi.spyOn(signal, "then");
      for (let iteration = 0; iteration < 1_000; iteration++) {
        const wait = waitForDeferredFetch(signal, 1);
        expect(budget.used).toBeGreaterThan(baseline);
        await vi.advanceTimersByTimeAsync(1);
        await wait;
        expect(budget.used).toBe(baseline);
      }
      expect(reactions).not.toHaveBeenCalled();
      reactions.mockRestore();
      settlement.complete();
      await signal;
      expect(budget.used).toBe(0);
      expect(vi.getTimerCount()).toBe(0);
    } finally { settlement.complete(); vi.useRealTimers(); }
  });

  it("admits concurrent waiters before timers and permits retry after reclaim", async () => {
    vi.useFakeTimers();
    const budget = new StorageMemoryBudget(16 * 1024);
    const settlement = new DeferredFetchSignal(budget);
    try {
      const signal = settlement.promise;
      const baseline = budget.used;
      const occupied = budget.reserve(budget.limit - budget.used);
      await expect(waitForDeferredFetch(signal, 100)).rejects.toMatchObject({ code: "ENOMEM" });
      expect(budget.used).toBe(budget.limit);
      expect(vi.getTimerCount()).toBe(0);
      occupied.release();
      const waits = Array.from({ length: 4 }, () => waitForDeferredFetch(signal, 100));
      expect(vi.getTimerCount()).toBe(4);
      expect(budget.used).toBeGreaterThan(baseline);
      settlement.complete();
      await Promise.all(waits);
      expect(vi.getTimerCount()).toBe(0);
      expect(budget.used).toBe(0);
    } finally { settlement.complete(); vi.useRealTimers(); }
  });

  it("waitForDeferredFetch returns on settlement, not at its bound", async () => {
    const settlement = new DeferredFetchSignal(new StorageMemoryBudget());
    const started = Date.now();
    const wait = waitForDeferredFetch(settlement.promise, 10_000);
    setTimeout(() => settlement.complete(), 5);
    await wait;
    expect(Date.now() - started).toBeLessThan(5_000);
  });

  it("waitForDeferredFetch with nothing in flight is the plain bounded delay", async () => {
    const started = Date.now();
    await waitForDeferredFetch(null, 20);
    expect(Date.now() - started).toBeGreaterThanOrEqual(15);
  });
});
