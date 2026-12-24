import { postSparePreparation, SPARE_WORKERS, SpareWorkerPool } from "./spare-worker-pool";
import type { WorkerAdapter, WorkerHandle } from "./worker-adapter";
import { isSpareWorkerRetiredMessage, SPARE_WORKER_RETIRE } from "./worker-protocol";
import type { DirectKernelPreparation } from "./kernel-worker";

export class BrowserWorkerAdapter implements WorkerAdapter {
  private entryUrl: string | URL;
  private readonly spares: SpareWorkerPool<Worker>;
  private sparePreparation: (() => DirectKernelPreparation | undefined) | undefined;

  constructor(entryUrl: string | URL) {
    this.entryUrl = entryUrl;
    this.spares = new SpareWorkerPool(
      SPARE_WORKERS,
      (failed) => {
        const worker = this.constructWorker();
        // The taking launch's handle replaces this listener.
        worker.onerror = failed;
        postSparePreparation(worker, this.sparePreparation);
        return worker;
      },
      (worker, failed) => failed ? worker.terminate() : retireSpare(worker),
    );
  }

  createWorker(workerData: unknown, transfer: Transferable[] = []): WorkerHandle {
    return initializeBrowserWorker(
      this.spares.take() ?? this.constructWorker(),
      workerData,
      transfer,
      // A realm whose process ended idle goes back to the spares. The next
      // launch's handle replaces this listener.
      (idle) => this.spares.give(idle, (failed) => { idle.onerror = failed; }),
    );
  }

  setSparePreparation(preparation: () => DirectKernelPreparation | undefined): void {
    this.sparePreparation = preparation;
  }

  /**
   * End the spare Workers; resolves once each has ended. Launched Workers
   * keep their own owners.
   */
  dispose(): Promise<void> {
    return this.spares.dispose();
  }

  private constructWorker(): Worker {
    // Keep process and thread Workers module Workers: Firefox crashes when a
    // Worker terminates a nested classic Worker that is still starting
    // (docs/measurements/2026-10-28-firefox-nested-classic-worker-termination.md).
    return new Worker(this.entryUrl, { type: "module" });
  }
}

/**
 * End a spare that no launch took, after its entry has loaded.
 *
 * WHY: a browser Worker fetches and evaluates its entry module graph after
 * construction, and terminate() cancels whatever part of that load is still
 * in flight. A launch refills the pool, so a machine destroyed soon after
 * its last fork, exec or spawn found its new spares mid-load, and the
 * terminate aborted their module requests (dozens per spare under Vite's
 * unbundled development graph). The entry reads this message only from its
 * event loop, after the load, and answers before it closes, so the
 * terminate() that follows cancels nothing. A load failure reports an error
 * instead. A load that never settles is bounded by the kernel Worker's own
 * destroy, which ends this realm with its nested Workers.
 */
function retireSpare(worker: Worker): Promise<void> {
  return new Promise((resolve) => {
    const end = () => {
      worker.onmessage = null;
      worker.onerror = null;
      worker.terminate();
      resolve();
    };
    worker.onmessage = (event: MessageEvent) => {
      if (isSpareWorkerRetiredMessage(event.data)) end();
    };
    worker.onerror = end;
    worker.postMessage(SPARE_WORKER_RETIRE);
  });
}

export function initializeBrowserWorker(
  worker: Worker,
  workerData: unknown,
  transfer: Transferable[] = [],
  recycle?: (worker: Worker) => boolean,
): WorkerHandle {
  // Web Workers don't have workerData — send init data via postMessage
  try {
    worker.postMessage(workerData, transfer);
  } catch (error) {
    // No handle owns this Worker yet. Terminate the exact constructed realm
    // synchronously, then preserve the structured-clone failure for the
    // caller's existing launch/fatal boundary.
    try {
      worker.terminate();
    } catch {
      // The initial post failure is the authoritative launch error.
    }
    throw error;
  }
  // Install callbacks only after the initial post succeeds. A failed clone
  // therefore leaves neither a Worker realm nor unreachable callbacks.
  return new BrowserWorkerHandle(worker, recycle);
}

/** A handle for a Worker whose first message the caller sends itself, as
 * when it must transfer a MessagePort with it. */
export function wrapBrowserWorker(worker: Worker): WorkerHandle {
  return new BrowserWorkerHandle(worker);
}

class BrowserWorkerHandle implements WorkerHandle {
  private worker: Worker;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  private handlers = new Map<string, Set<(...args: any[]) => void>>();
  private terminated = false;
  private terminationPromise: Promise<number> | null = null;

  /** The Worker's process ended idle and its realm waits for another. */
  private idle = false;
  /** The Worker went back to the spare pool; this handle no longer owns it. */
  private released = false;

  /** `recycle` takes back an idle Worker; it returns false to refuse it. */
  constructor(worker: Worker, private readonly recycle?: (worker: Worker) => boolean) {
    this.worker = worker;
    worker.onmessage = (e: MessageEvent) => {
      // worker-entry-browser.ts marks the fence reusable when the process's
      // activation returned and left the realm idle.
      if (e.data?.type === "memory_quiescent" && e.data.reusable === true) this.idle = true;
      for (const h of this.handlers.get("message") ?? []) h(e.data);
    };
    worker.onerror = (e: ErrorEvent) => {
      for (const h of this.handlers.get("error") ?? []) h(new Error(e.message));
      // Worker errors are unrecoverable — synthesize an exit event
      if (!this.terminated) {
        this.terminated = true;
        for (const h of this.handlers.get("exit") ?? []) h(1);
      }
    };
  }

  postMessage(message: unknown, transfer?: Transferable[]): void {
    if (this.released) return;
    this.worker.postMessage(message, transfer ?? []);
  }

  on(event: "message", handler: (message: unknown) => void): void;
  on(event: "error", handler: (error: Error) => void): void;
  on(event: "exit", handler: (code: number) => void): void;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  on(event: string, handler: (...args: any[]) => void): void {
    let set = this.handlers.get(event);
    if (!set) {
      set = new Set();
      this.handlers.set(event, set);
    }
    set.add(handler);
  }

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  off(event: string, handler: (...args: any[]) => void): void {
    this.handlers.get(event)?.delete(handler);
  }

  async terminate(): Promise<number> {
    if (this.terminationPromise) return this.terminationPromise;
    this.terminationPromise = this.terminateOnce();
    return this.terminationPromise;
  }

  private async terminateOnce(): Promise<number> {
    // Terminate immediately, with no cooperative "please shut down" handshake.
    // A process worker is never idle in its JS event loop while alive: it is
    // always either executing wasm or parked in an in-wasm Atomics.wait on the
    // syscall channel (e.g. musl's post-exit_group _Exit loop, or a blocked
    // read/accept). In neither state can it observe a postMessage, so the old
    // handshake never got an ack and just stalled ~500ms per teardown before
    // force-terminating anyway — 500ms that landed on the critical path of the
    // *next* command via waitForProcessTeardowns(). The kernel owns all
    // authoritative process state (kernel worker + shared memory), so hard
    // termination loses nothing. Matches the Node host, whose
    // NodeWorkerHandle.terminate() has always terminated immediately.
    //
    // The exception is a realm whose process ended idle: it is back in its
    // event loop and holds no process state, so it returns to the spare pool.
    // Starting a Worker and evaluating the entry costs a launch more than its
    // init does.
    if (this.idle && !this.terminated && this.recycle !== undefined) {
      this.released = true;
      this.worker.onmessage = null;
      this.worker.onerror = null;
      if (!this.recycle(this.worker)) this.worker.terminate();
    } else {
      this.worker.terminate();
    }
    if (!this.terminated) {
      this.terminated = true;
      for (const h of this.handlers.get("exit") ?? []) h(0);
    }
    return 0;
  }
}
