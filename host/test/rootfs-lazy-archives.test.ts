import { describe, it, expect, vi } from "vitest";
import { StorageMemoryBudget } from "../src/vfs/storage-memory-budget";
import {
  buildRootfsResolution,
  waitForDeferredFetch,
  type ResolutionKernel,
  type ResolutionSink,
  type ResolveBytes,
} from "../src/vfs/rootfs-lazy-archives";
import { MAX_RESOLVED_STORE_IO_BYTES } from "../src/vfs/resolved-store";

/**
 * The host half of deferred-resource resolution: resolve an address the kernel
 * names, hand every byte to the kernel, report the outcome, and run the
 * kernel's background steps. What the bytes mean (storage, checking,
 * readiness) is the kernel's and is tested in `runtime-core::resolved`.
 */

const STEP_MORE = 1;
const STEP_SETTLED = 2;

/** A kernel that records the calls a resolution makes and runs scheduled
 * background steps only when the test says so. */
function recordingKernel(steps: number[] = []) {
  const calls: string[] = [];
  const queue: Array<() => void> = [];
  const kernel: ResolutionKernel = {
    resolveData: (request, bytes) => { calls.push(`data ${request} ${bytes.byteLength}`); return 0; },
    resolveRestart: (request) => { calls.push(`restart ${request}`); return 0; },
    resolveEnd: (request, status) => { calls.push(`end ${request} ${status}`); return status === 0 ? STEP_MORE : STEP_SETTLED; },
    backgroundStep: () => { calls.push("step"); return steps.shift() ?? 0; },
    schedule: (work) => { queue.push(work); },
  };
  const runQueue = () => { while (queue.length > 0) queue.shift()!(); };
  return { kernel, calls, queue, runQueue };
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
    finish: async (write: (sink: ResolutionSink) => number) => {
      try { resolve(write(sink)); } catch (error) { reject(error); throw error; }
    },
    fail: (error: unknown) => reject(error),
  };
}

function flush(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

describe("deferred resource resolution", () => {
  it("hands every byte to the kernel in store-sized pieces, ends it, and runs background steps until none remain", async () => {
    const { kernel, calls, runQueue } = recordingKernel([STEP_MORE, STEP_SETTLED]);
    const transfer = gatedResolve();
    const { resolution, whenSettles } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    expect(resolution.resolve(7, "kandelo-asset:a", 3 * MAX_RESOLVED_STORE_IO_BYTES, false)).toBe(0);
    expect(transfer.calls[0]).toMatchObject({ uri: "kandelo-asset:a", size: 3 * MAX_RESOLVED_STORE_IO_BYTES, reload: false });
    const settled = whenSettles();
    expect(settled).not.toBeNull();
    await transfer.started;
    await transfer.finish((sink) => {
      sink.reset();
      // One large network chunk: the kernel receives it in store-sized pieces.
      sink.write(new Uint8Array(2 * MAX_RESOLVED_STORE_IO_BYTES + 5));
      return 2 * MAX_RESOLVED_STORE_IO_BYTES + 5;
    });
    await flush();
    expect(calls).toEqual([
      "restart 7",
      `data 7 ${MAX_RESOLVED_STORE_IO_BYTES}`,
      `data 7 ${MAX_RESOLVED_STORE_IO_BYTES}`,
      "data 7 5",
      "end 7 0",
    ]);
    // Checking is the kernel's background work, on the Worker's task queue.
    expect(whenSettles()).not.toBeNull();
    runQueue();
    expect(calls.filter((call) => call === "step")).toHaveLength(2);
    await settled;
    expect(whenSettles()).toBeNull();
  });

  it("ends a failed transfer with its errno, and settles readers", async () => {
    const { kernel, calls } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution, whenSettles } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    resolution.resolve(3, "a", 10, true);
    expect(transfer.calls[0]!.reload).toBe(true);
    const settled = whenSettles()!;
    await transfer.started;
    transfer.fail(Object.assign(new Error("stalled"), { name: "TimeoutError" }));
    await settled;
    expect(calls).toEqual(["end 3 -110"]);
    expect(whenSettles()).toBeNull();
  });

  it("stops a transfer the kernel refused without ending it a second time", async () => {
    const { kernel, calls } = recordingKernel();
    kernel.resolveData = (request) => { calls.push(`data ${request}`); return -27; };
    const transfer = gatedResolve();
    const { resolution, whenSettles } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    resolution.resolve(4, "a", 1, false);
    const settled = whenSettles()!;
    await transfer.started;
    await expect(transfer.finish((sink) => { sink.write(new Uint8Array(2)); return 2; })).rejects.toThrow();
    await settled;
    expect(calls).toEqual(["data 4"]);
  });

  it("aborts a cancelled or disposed transfer and ignores its late completion", async () => {
    const { kernel, calls } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution, whenSettles, dispose } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    resolution.resolve(5, "a", 1, false);
    await transfer.started;
    resolution.cancel(5);
    expect(transfer.calls[0]!.signal.aborted).toBe(true);
    await transfer.finish(() => 1);
    await flush();
    expect(calls).toEqual([]);
    expect(whenSettles()).toBeNull();
    dispose();
    expect(resolution.resolve(6, "b", 1, false)).toBe(-5);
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
    const { kernel } = recordingKernel();
    const transfer = gatedResolve();
    const events: Array<{ status: string; error?: string }> = [];
    const { resolution } = buildRootfsResolution(transfer.resolveBytes, () => kernel, (event) => events.push(event));
    resolution.resolve(1, "asset", 3, false);
    await transfer.started;
    await transfer.finish((sink) => { sink.write(new Uint8Array(3)); return 3; });
    await flush();
    resolution.rejected("asset");
    expect(events.map((event) => event.status)).toEqual(["started", "complete", "error"]);
    expect(events.at(-1)!.error).toMatch(/size or SHA-256 mismatch/);
  });
});

describe("deferred resolution settlement", () => {
  it("reclaims timed waiters without accumulating promise reactions on a pending resolution", async () => {
    vi.useFakeTimers();
    const budget = new StorageMemoryBudget(32 * 1024);
    const { kernel } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution, whenSettles, dispose } = buildRootfsResolution(transfer.resolveBytes, () => kernel, undefined, budget);
    try {
      resolution.resolve(1, "u", 1, false);
      const signal = whenSettles()!;
      const baseline = budget.used;
      const reactions = vi.spyOn(signal, "then");
      for (let iteration = 0; iteration < 1_000; iteration++) {
        expect(whenSettles()).toBe(signal);
        const wait = waitForDeferredFetch(signal, 1);
        expect(budget.used).toBeGreaterThan(baseline);
        await vi.advanceTimersByTimeAsync(1);
        await wait;
        expect(budget.used).toBe(baseline);
      }
      expect(reactions).not.toHaveBeenCalled();
      reactions.mockRestore();
      dispose();
      await signal;
      expect(budget.used).toBe(0);
      expect(vi.getTimerCount()).toBe(0);
    } finally { dispose(); vi.useRealTimers(); }
  });

  it("admits concurrent waiters before timers and permits retry after reclaim", async () => {
    vi.useFakeTimers();
    const budget = new StorageMemoryBudget(16 * 1024);
    const { kernel } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution, whenSettles, dispose } = buildRootfsResolution(transfer.resolveBytes, () => kernel, undefined, budget);
    try {
      resolution.resolve(1, "u", 1, false);
      const signal = whenSettles()!;
      const baseline = budget.used;
      const occupied = budget.reserve(budget.limit - budget.used);
      await expect(waitForDeferredFetch(signal, 100)).rejects.toMatchObject({ code: "ENOMEM" });
      expect(budget.used).toBe(budget.limit);
      expect(vi.getTimerCount()).toBe(0);
      occupied.release();
      const waits = Array.from({ length: 4 }, () => waitForDeferredFetch(signal, 100));
      expect(vi.getTimerCount()).toBe(4);
      expect(budget.used).toBeGreaterThan(baseline);
      resolution.cancel(1);
      await Promise.all(waits);
      expect(vi.getTimerCount()).toBe(0);
      expect(whenSettles()).toBeNull();
      dispose();
      expect(budget.used).toBe(0);
    } finally { dispose(); vi.useRealTimers(); }
  });

  it("waitForDeferredFetch returns on settlement, not at its bound", async () => {
    const { kernel } = recordingKernel();
    const transfer = gatedResolve();
    const { resolution, whenSettles } = buildRootfsResolution(transfer.resolveBytes, () => kernel);
    resolution.resolve(1, "u", 1, false);
    const started = Date.now();
    const wait = waitForDeferredFetch(whenSettles(), 10_000);
    await transfer.started;
    setTimeout(() => transfer.fail(new Error("offline")), 5);
    await wait;
    expect(Date.now() - started).toBeLessThan(5_000);
  });

  it("waitForDeferredFetch with nothing in flight is the plain bounded delay", async () => {
    const started = Date.now();
    await waitForDeferredFetch(null, 20);
    expect(Date.now() - started).toBeGreaterThanOrEqual(15);
  });
});
