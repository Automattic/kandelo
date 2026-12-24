import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { BrowserWorkerAdapter } from "../src/worker-adapter-browser";
import type { DirectKernelPreparation } from "../src/kernel-worker";

// ---------------------------------------------------------------------------
// Mock Web Worker for Node.js test environment
// ---------------------------------------------------------------------------

class MockBrowserWorker {
  url: string | URL;
  options: any;
  onmessage: ((e: { data: unknown }) => void) | null = null;
  onerror: ((e: { message: string }) => void) | null = null;
  sentMessages: unknown[] = [];
  terminated = false;

  constructor(url: string | URL, options?: any) {
    this.url = url;
    this.options = options;
  }

  postMessage(msg: unknown, _transfer?: any[]) {
    this.sentMessages.push(msg);
  }

  terminate() {
    this.terminated = true;
  }

  // --- Test helpers ---

  simulateMessage(data: unknown) {
    this.onmessage?.({ data });
  }

  simulateError(message: string) {
    this.onerror?.({ message });
  }
}

// Keep a reference to the last constructed MockBrowserWorker so tests
// can interact with it after BrowserWorkerAdapter creates one internally.
let lastMockWorker: MockBrowserWorker | null = null;
const OriginalMockBrowserWorker = MockBrowserWorker;

function TrackingMockBrowserWorker(
  this: MockBrowserWorker,
  url: string | URL,
  options?: any,
) {
  const instance = new OriginalMockBrowserWorker(url, options);
  lastMockWorker = instance;
  return instance;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

describe("BrowserWorkerAdapter", () => {
  beforeEach(() => {
    lastMockWorker = null;
    vi.stubGlobal("Worker", TrackingMockBrowserWorker);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  // ---- createWorker -------------------------------------------------------

  describe("createWorker", () => {
    it("should create a Worker with the entry URL and module type", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      adapter.createWorker({ pid: 100 });

      expect(lastMockWorker).not.toBeNull();
      expect(lastMockWorker!.url).toBe("worker.js");
      expect(lastMockWorker!.options).toEqual({ type: "module" });
    });

    it("should accept a URL object as entry", () => {
      const url = new URL("https://example.com/worker.js");
      const adapter = new BrowserWorkerAdapter(url);
      adapter.createWorker({});

      expect(lastMockWorker!.url).toBe(url);
    });

    it("should send workerData via postMessage", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const initData = { type: "init", pid: 42, wasmBytes: new ArrayBuffer(8) };
      adapter.createWorker(initData);

      expect(lastMockWorker!.sentMessages).toHaveLength(1);
      expect(lastMockWorker!.sentMessages[0]).toEqual(initData);
    });

    it("should return a WorkerHandle", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});

      expect(handle).toBeDefined();
      expect(typeof handle.postMessage).toBe("function");
      expect(typeof handle.on).toBe("function");
      expect(typeof handle.off).toBe("function");
      expect(typeof handle.terminate).toBe("function");
    });

    it("terminates the exact Worker when its initial post cannot be cloned", () => {
      const cloneFailure = new DOMException(
        "workerData could not be cloned",
        "DataCloneError",
      );
      let constructions = 0;
      let postAttempts = 0;
      let terminations = 0;
      class InitialPostFailureWorker extends MockBrowserWorker {
        constructor(url: string | URL, options?: any) {
          super(url, options);
          constructions += 1;
          lastMockWorker = this;
        }

        override postMessage(_msg: unknown, _transfer?: any[]): void {
          postAttempts += 1;
          throw cloneFailure;
        }

        override terminate(): void {
          terminations += 1;
          super.terminate();
        }
      }
      vi.stubGlobal("Worker", InitialPostFailureWorker);
      const adapter = new BrowserWorkerAdapter("worker.js");

      expect(() => adapter.createWorker({ pid: 42 })).toThrow(cloneFailure);
      expect(constructions).toBe(1);
      expect(postAttempts).toBe(1);
      expect(terminations).toBe(1);
      expect(lastMockWorker!.terminated).toBe(true);
      expect(lastMockWorker!.onmessage).toBeNull();
      expect(lastMockWorker!.onerror).toBeNull();
    });
  });

  // ---- spare Workers ------------------------------------------------------

  describe("spare Workers", () => {
    let constructed: MockBrowserWorker[];

    beforeEach(() => {
      vi.useFakeTimers();
      constructed = [];
      vi.stubGlobal("Worker", function (url: string | URL, options?: any) {
        const instance = new OriginalMockBrowserWorker(url, options);
        constructed.push(instance);
        return instance;
      });
    });

    afterEach(() => {
      vi.useRealTimers();
    });

    it("posts a later launch's init to a Worker started before the launch", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      adapter.createWorker({ pid: 1 });
      vi.runAllTimers();
      expect(constructed).toHaveLength(3);
      const spare = constructed[1];
      expect(spare.url).toBe("worker.js");
      expect(spare.options).toEqual({ type: "module" });
      expect(spare.sentMessages).toEqual([]);

      const handle = adapter.createWorker({ pid: 2 });
      expect(constructed).toHaveLength(3);
      expect(spare.sentMessages).toEqual([{ pid: 2 }]);
      const messages: unknown[] = [];
      handle.on("message", (message) => messages.push(message));
      spare.simulateMessage({ type: "ready", pid: 2 });
      expect(messages).toEqual([{ type: "ready", pid: 2 }]);
    });

    it("sends each spare it starts, and only spares, the direct-kernel preparation", () => {
      const preparation = { kernelId: 7 } as unknown as DirectKernelPreparation;
      let available: DirectKernelPreparation | undefined;
      const adapter = new BrowserWorkerAdapter("worker.js");
      adapter.setSparePreparation(() => available);
      // No kernel yet: the first spares are sent nothing.
      adapter.createWorker({ pid: 1 });
      vi.runAllTimers();
      expect(constructed.slice(1).map((worker) => worker.sentMessages)).toEqual([[], []]);
      available = preparation;
      adapter.createWorker({ pid: 2 });
      vi.runAllTimers();
      expect(constructed).toHaveLength(4);
      // The launch Worker gets its init; the new spare gets the preparation first.
      expect(constructed[0].sentMessages).toEqual([{ pid: 1 }]);
      expect(constructed[1].sentMessages).toEqual([{ pid: 2 }]);
      expect(constructed[3].sentMessages).toEqual([{ type: "direct_prepare", preparation }]);
      // Spares are taken oldest first.
      adapter.createWorker({ pid: 3 });
      expect(constructed[2].sentMessages).toEqual([{ pid: 3 }]);
      adapter.createWorker({ pid: 4 });
      expect(constructed[3].sentMessages).toEqual([
        { type: "direct_prepare", preparation },
        { pid: 4 },
      ]);
    });

    it("gives a Worker whose process ended idle to the next launch", async () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const first = adapter.createWorker({ pid: 1 });
      const worker = constructed[0];
      const messages: unknown[] = [];
      const exits: number[] = [];
      first.on("message", (message) => messages.push(message));
      first.on("exit", (code) => exits.push(code));
      const fence = { type: "memory_quiescent", pid: 1, reusable: true };
      worker.simulateMessage(fence);
      expect(messages).toEqual([fence]);

      await expect(first.terminate()).resolves.toBe(0);
      expect(worker.terminated).toBe(false);
      expect(exits).toEqual([0]);

      const second = adapter.createWorker({ pid: 2 });
      expect(worker.sentMessages).toEqual([{ pid: 1 }, { pid: 2 }]);
      const later: unknown[] = [];
      second.on("message", (message) => later.push(message));
      worker.simulateMessage({ type: "ready", pid: 2 });
      expect(later).toEqual([{ type: "ready", pid: 2 }]);
      // The first owner no longer hears from the Worker, writes to it or ends it.
      expect(messages).toEqual([fence]);
      first.postMessage({ type: "late" });
      await first.terminate();
      expect(worker.sentMessages).toHaveLength(2);
      expect(worker.terminated).toBe(false);
      expect(exits).toEqual([0]);

      // The second process did not end idle, so its Worker ends with it.
      worker.simulateMessage({ type: "memory_quiescent", pid: 2 });
      await second.terminate();
      expect(worker.terminated).toBe(true);
    });

    it("ends an idle Worker the pool has no room for, or that failed while it waited", async () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handles = [1, 2, 3, 4, 5].map((pid) => adapter.createWorker({ pid }));
      const launched = constructed.slice(0, 5);
      launched.forEach((worker, index) =>
        worker.simulateMessage({ type: "memory_quiescent", pid: index + 1, reusable: true }));
      for (const handle of handles) await handle.terminate();
      expect(launched.map((worker) => worker.terminated)).toEqual([false, false, false, false, true]);

      // The pool hands out the last Worker it got back first.
      launched[3].simulateError("the realm failed while idle");
      adapter.createWorker({ pid: 6 });
      expect(launched[3].terminated).toBe(true);
      expect(launched[2].sentMessages).toEqual([{ pid: 3 }, { pid: 6 }]);
    });

    it("skips and terminates a spare that failed before a launch took it", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      adapter.createWorker({ pid: 1 });
      vi.runAllTimers();
      const [, failed, ready] = constructed;
      failed.simulateError("worker entry failed to load");

      adapter.createWorker({ pid: 2 });
      expect(failed.terminated).toBe(true);
      expect(failed.sentMessages).toEqual([]);
      expect(ready.sentMessages).toEqual([{ pid: 2 }]);
    });

    it("ends each spare on dispose only after its entry answers, and starts no more", async () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      adapter.createWorker({ pid: 1 });
      vi.runAllTimers();
      const [launched, loaded, loading] = constructed;
      let disposed = false;
      const disposal = adapter.dispose().then(() => { disposed = true; });

      // Terminating a Worker whose entry is still loading cancels its module
      // requests, so dispose asks each spare to end and waits for its entry.
      for (const spare of [loaded, loading]) {
        expect(spare.sentMessages).toEqual([{ type: "spare_retire" }]);
        expect(spare.terminated).toBe(false);
      }
      loaded.simulateMessage({ type: "spare_retired" });
      expect(loaded.terminated).toBe(true);
      await Promise.resolve();
      expect(disposed).toBe(false);
      expect(loading.terminated).toBe(false);
      loading.simulateMessage({ type: "spare_retired" });
      await disposal;
      expect(loading.terminated).toBe(true);
      expect(launched.terminated).toBe(false);

      adapter.createWorker({ pid: 2 });
      vi.runAllTimers();
      expect(constructed).toHaveLength(4);
      expect(constructed[3].sentMessages).toEqual([{ pid: 2 }]);
    });

    it("ends a spare on dispose when its entry fails to load", async () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      adapter.createWorker({ pid: 1 });
      vi.runAllTimers();
      const [, failedEarly, failsLater] = constructed;
      failedEarly.simulateError("worker entry failed to load");
      const disposal = adapter.dispose();

      // A spare that already failed has no entry to answer.
      expect(failedEarly.sentMessages).toEqual([]);
      expect(failedEarly.terminated).toBe(true);
      expect(failsLater.terminated).toBe(false);
      failsLater.simulateError("worker entry failed to load");
      await disposal;
      expect(failsLater.terminated).toBe(true);
    });
  });

  // ---- BrowserWorkerHandle message routing --------------------------------

  describe("message event routing", () => {
    it("should route Worker onmessage to registered message handlers", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      const received: unknown[] = [];

      handle.on("message", (msg) => received.push(msg));
      lastMockWorker!.simulateMessage({ type: "ready", pid: 100 });

      expect(received).toHaveLength(1);
      expect(received[0]).toEqual({ type: "ready", pid: 100 });
    });

    it("should support multiple message handlers", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      const a: unknown[] = [];
      const b: unknown[] = [];

      handle.on("message", (msg) => a.push(msg));
      handle.on("message", (msg) => b.push(msg));
      lastMockWorker!.simulateMessage("hello");

      expect(a).toEqual(["hello"]);
      expect(b).toEqual(["hello"]);
    });

    it("should not throw when message fires with no handlers", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      adapter.createWorker({});

      // No handlers registered -- should not throw
      expect(() => lastMockWorker!.simulateMessage("orphan")).not.toThrow();
    });
  });

  // ---- BrowserWorkerHandle error routing ----------------------------------

  describe("error event routing", () => {
    it("should route Worker onerror to registered error handlers as Error", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      const errors: Error[] = [];

      handle.on("error", (err) => errors.push(err));
      lastMockWorker!.simulateError("something went wrong");

      expect(errors).toHaveLength(1);
      expect(errors[0]).toBeInstanceOf(Error);
      expect(errors[0].message).toBe("something went wrong");
    });

    it("should not throw when error fires with no handlers", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      adapter.createWorker({});

      expect(() =>
        lastMockWorker!.simulateError("unhandled"),
      ).not.toThrow();
    });
  });

  // ---- BrowserWorkerHandle postMessage ------------------------------------

  describe("postMessage forwarding", () => {
    it("should forward postMessage to the underlying Worker", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});

      // First message is the workerData init, so start fresh
      lastMockWorker!.sentMessages.length = 0;

      handle.postMessage({ type: "exec", cmd: "ls" });
      expect(lastMockWorker!.sentMessages).toEqual([
        { type: "exec", cmd: "ls" },
      ]);
    });

    it("should pass transfer array when provided", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      lastMockWorker!.sentMessages.length = 0;

      // Spy on the underlying postMessage to verify transfer argument
      const spy = vi.spyOn(lastMockWorker!, "postMessage");
      const buf = new ArrayBuffer(16);
      handle.postMessage(buf, [buf]);

      expect(spy).toHaveBeenCalledWith(buf, [buf]);
    });

    it("should pass empty array when no transfer argument given", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      lastMockWorker!.sentMessages.length = 0;

      const spy = vi.spyOn(lastMockWorker!, "postMessage");
      handle.postMessage("ping");

      expect(spy).toHaveBeenCalledWith("ping", []);
    });
  });

  // ---- BrowserWorkerHandle terminate --------------------------------------

  describe("terminate", () => {
    it("should terminate immediately without a cooperative shutdown handshake", async () => {
      // A process worker is always inside wasm (running or parked in an in-wasm
      // Atomics.wait) and can never observe a shutdown postMessage, so we hard
      // terminate directly rather than waiting on an ack that never arrives.
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      lastMockWorker!.sentMessages.length = 0;

      await handle.terminate();

      expect(lastMockWorker!.sentMessages).toEqual([]);
      expect(lastMockWorker!.terminated).toBe(true);
    });

    it("should call terminate on the underlying Worker", async () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});

      await handle.terminate();
      expect(lastMockWorker!.terminated).toBe(true);
    });

    it("should fire exit handlers with code 0", async () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      const exitCodes: number[] = [];

      handle.on("exit", (code) => exitCodes.push(code));
      await handle.terminate();

      expect(exitCodes).toEqual([0]);
    });

    it("should return 0", async () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      const code = await handle.terminate();
      expect(code).toBe(0);
    });
  });

  // ---- BrowserWorkerHandle off (unregister) -------------------------------

  describe("off (unregister handler)", () => {
    it("should stop dispatching to a removed message handler", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      const received: unknown[] = [];

      const handler = (msg: unknown) => received.push(msg);
      handle.on("message", handler);
      lastMockWorker!.simulateMessage("first");
      expect(received).toHaveLength(1);

      handle.off("message", handler);
      lastMockWorker!.simulateMessage("second");
      expect(received).toHaveLength(1); // still 1
    });

    it("should stop dispatching to a removed error handler", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      const errors: Error[] = [];

      const handler = (err: Error) => errors.push(err);
      handle.on("error", handler);
      lastMockWorker!.simulateError("first");
      expect(errors).toHaveLength(1);

      handle.off("error", handler);
      lastMockWorker!.simulateError("second");
      expect(errors).toHaveLength(1);
    });

    it("should stop dispatching to a removed exit handler", async () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});
      const codes: number[] = [];

      const handler = (code: number) => codes.push(code);
      handle.on("exit", handler);
      handle.off("exit", handler);
      await handle.terminate();

      expect(codes).toHaveLength(0);
    });

    it("should be a no-op for unregistered handlers", () => {
      const adapter = new BrowserWorkerAdapter("worker.js");
      const handle = adapter.createWorker({});

      // Should not throw even when removing a handler that was never added
      expect(() => handle.off("message", () => {})).not.toThrow();
    });
  });
});
