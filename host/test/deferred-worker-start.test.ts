import { groupMemoryLayout } from './support/group-memory-layout';
import { describe, expect, it, vi } from "vitest";
import { createWorkerAbsence, DeferredWorkerHandle } from "../src/program/deferred-worker-handle";
import type { WorkerAbsence } from "../src/program/deferred-worker-handle";
import {
  type CentralizedKernelCallbacks,
  createKernelDriverTestDouble,
} from "../src/kernel/driver";
import { KernelReentrantEntryError } from "../src/kernel/entry-gate";
import { MockWorkerAdapter } from "../src/shared/worker-adapter";
import {
  ABI_SYSCALLS,
  CHANNEL_STATUS_COMPLETE,
  CH_ARGS,
  CH_ARG_SIZE,
  CH_ERRNO,
  CH_RETURN,
  CH_STATUS,
  CH_SYSCALL,
  PROCESS_STATE_EXITED,
  PROCESS_STATE_RUNNING,
  PROCESS_STATE_STOPPED,
  HOST_PROCESS_FAILURES,
} from "../src/generated/abi";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";


describe("DeferredWorkerHandle", () => {
  it("does not construct or dispatch to a Worker before start", () => {
    const adapter = new MockWorkerAdapter();
    const handle = new DeferredWorkerHandle(() =>
      adapter.createWorker({ pid: 41 }),
    );
    const messages: unknown[] = [];
    handle.on("message", (message) => messages.push(message));
    handle.postMessage({ type: "queued" });

    expect(adapter.allWorkers).toHaveLength(0);
    expect(handle.start()).toBe(true);
    expect(adapter.allWorkers).toHaveLength(1);
    expect(adapter.lastWorkerData).toEqual({ pid: 41 });
    expect(adapter.lastWorker!.sentMessages).toEqual([{ type: "queued" }]);

    adapter.lastWorker!.simulateMessage({ type: "ready" });
    expect(messages).toEqual([{ type: "ready" }]);
  });

  it('removes exact listeners from a retired backing after dropping its strong reference', async () => {
    const adapter = new MockWorkerAdapter(), handle = new DeferredWorkerHandle(() => adapter.createWorker({}));
    const message = vi.fn(), exit = vi.fn(); handle.on('message', message); handle.on('exit', exit); handle.start();
    const backing = adapter.lastWorker!;
    await handle.terminate();
    expect((handle as any).worker).toBeNull();
    handle.off('message', message); handle.off('exit', exit);
    backing.simulateMessage({ type: 'stale' }); backing.simulateExit(0);
    expect(message).not.toHaveBeenCalled(); expect(exit).not.toHaveBeenCalled();
  });
  it("permanently cancels construction when terminated before start", async () => {
    const create = vi.fn(() => new MockWorkerAdapter().createWorker({}));
    const handle = new DeferredWorkerHandle(create);

    await handle.terminate();

    expect(handle.start()).toBe(false);
    expect(create).not.toHaveBeenCalled();
  });

  it("rethrows synchronous construction failure to the lifecycle rollback path", () => {
    const failure = new Error("Worker constructor failed");
    const create = vi.fn(() => {
      throw failure;
    });
    const onError = vi.fn();
    const handle = new DeferredWorkerHandle(create);
    handle.on("error", onError);
    handle.postMessage({ type: "queued" });

    expect(() => handle.start()).toThrow(failure);
    expect(onError).not.toHaveBeenCalled();
    expect(handle.start()).toBe(false);
    expect(create).toHaveBeenCalledOnce();
  });

  it("drops captured factories and queued handlers after start or cancel", async () => {
    const adapter = new MockWorkerAdapter();
    const started = new DeferredWorkerHandle(() =>
      adapter.createWorker({ pid: 41 }),
    );
    started.on("message", () => {});
    expect(started.start()).toBe(true);

    const canceled = new DeferredWorkerHandle(() =>
      adapter.createWorker({ pid: 42 }),
    );
    canceled.on("message", () => {});
    await canceled.terminate();

    for (const handle of [started, canceled]) {
      const internals = handle as unknown as {
        create: unknown;
        handlers: Map<string, unknown>;
      };
      expect(internals.create).toBeNull();
      expect(internals.handlers.size).toBe(0);
    }
  });
});

describe("sealed absence of a never-constructed Worker", () => {
  it("seals before reporting absence, drops init roots and blocks a later continue", async () => {
    const create = vi.fn(() => new MockWorkerAdapter().createWorker({}));
    const worker = new DeferredWorkerHandle(create);
    worker.postMessage({ memory: new WebAssembly.Memory({ initial: 1 }) });
    worker.on("message", () => {});
    const onProven = vi.fn(() => { expect(worker.start()).toBe(false); });
    const absent = createWorkerAbsence(worker, onProven);
    expect(absent.proven).toBe(false);
    expect(absent.seal()).toBe(true);
    expect(absent.seal()).toBe(true);
    await worker.terminate();
    expect(create).not.toHaveBeenCalled();
    expect(onProven).toHaveBeenCalledOnce();
    expect(worker.start()).toBe(false);
    const roots = worker as unknown as { create: unknown; handlers: Map<string, unknown>; pendingMessages: unknown[] };
    expect(roots.create).toBeNull();
    expect(roots.handlers.size).toBe(0);
    expect(roots.pendingMessages).toEqual([]);
  });

  it("knows that a Worker which the engine refused is absent, but not while it is asked for", () => {
    const early: boolean[] = [], reported = vi.fn();
    const worker: DeferredWorkerHandle = new DeferredWorkerHandle(() => {
      early.push(absent.seal());
      throw Error("no room for a Worker");
    });
    const absent = createWorkerAbsence(worker, reported);
    expect(() => worker.start()).toThrow("no room for a Worker");
    expect(early).toEqual([false]);
    expect(reported).not.toHaveBeenCalled();
    expect(absent.seal()).toBe(true);
    expect(reported).toHaveBeenCalledOnce();
  });

  it.each(["started", "unknown"] as const)("does not turn %s or termination into absence", async (mode) => {
    const backing = new MockWorkerAdapter().createWorker({});
    const worker: WorkerHandle = mode === "unknown" ? backing : new DeferredWorkerHandle(() => backing);
    if (worker instanceof DeferredWorkerHandle) expect(worker.start()).toBe(true);
    const reported = vi.fn(), absent = createWorkerAbsence(worker, reported);
    expect(absent.seal()).toBe(false);
    await worker.terminate();
    expect(absent.seal()).toBe(false);
    expect(absent.proven).toBe(false);
    expect(reported).not.toHaveBeenCalled();
  });

  it("rejects prototype claims, proxies and derived implementations without calling their seal claim", async () => {
    const claimed = vi.fn(() => true), onProven = vi.fn();
    const forged = Object.assign(Object.create(DeferredWorkerHandle.prototype), { sealNeverStarted: claimed });
    const actual = new DeferredWorkerHandle(() => new MockWorkerAdapter().createWorker({}));
    class DerivedWorker extends DeferredWorkerHandle {
      sealNeverStarted() { return claimed(); }
    }
    const derived = new DerivedWorker(() => new MockWorkerAdapter().createWorker({}));
    for (const unknown of [forged, new Proxy(actual, {}), derived]) {
      const absent = createWorkerAbsence(unknown, onProven);
      expect(absent.seal()).toBe(false);
      expect(absent.proven).toBe(false);
    }
    expect(claimed).not.toHaveBeenCalled();
    expect(onProven).not.toHaveBeenCalled();
    await actual.terminate(); await derived.terminate();
  });

  it("reports backing completion only after the exact returned terminate promise fulfills", async () => {
    let finish!: (code: number) => void;
    const stopped = new Promise<number>(resolve => { finish = resolve; });
    const backing = new MockWorkerAdapter().createWorker({});
    vi.spyOn(backing, "terminate").mockReturnValue(stopped);
    const worker = new DeferredWorkerHandle(() => backing);
    worker.start();
    const termination = worker.terminate();
    expect(DeferredWorkerHandle.hasCompletedBackingTermination(worker)).toBe(false);
    finish(7); await expect(termination).resolves.toBe(7);
    expect(DeferredWorkerHandle.hasCompletedBackingTermination(worker)).toBe(true);
    expect(createWorkerAbsence(worker, () => {}).seal()).toBe(false);
  });

  it("never reports a rejected backing termination as a completed join", async () => {
    const backing = new MockWorkerAdapter().createWorker({});
    vi.spyOn(backing, "terminate").mockRejectedValue(Error("native termination failed"));
    const worker = new DeferredWorkerHandle(() => backing);
    worker.start();
    await expect(worker.terminate()).rejects.toThrow("native termination failed");
    expect(DeferredWorkerHandle.hasCompletedBackingTermination(worker)).toBe(false);
    expect(createWorkerAbsence(worker, () => {}).seal()).toBe(false);
  });

  it("marks construction attempted before the factory can reenter absence checking", () => {
    let absent!: WorkerAbsence;
    const worker = new DeferredWorkerHandle(() => {
      expect(absent.seal()).toBe(false);
      return new MockWorkerAdapter().createWorker({});
    });
    absent = createWorkerAbsence(worker, () => { throw Error("false absence"); });
    expect(worker.start()).toBe(true);
    expect(absent.seal()).toBe(false);
  });
});
