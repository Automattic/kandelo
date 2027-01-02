import { postSparePreparation, SPARE_WORKERS, SpareWorkerPool } from "../spare-worker-pool";
import type { WorkerAdapter, WorkerHandle } from "../worker-adapter";
import { isSpareWorkerRetiredMessage, SPARE_WORKER_RETIRE } from "../../program/worker-protocol";
import type { DirectKernelPreparation } from "../../direct/direct-workers";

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
        worker.onerror = (event) => {
          event.preventDefault();
          failed();
        };
        postSparePreparation(worker, this.sparePreparation);
        return worker;
      },
      (worker, failed) => failed ? worker.terminate() : retireSpare(worker),
    );
  }

  createWorker(workerData: unknown, transfer: Transferable[] = []): WorkerHandle {
    return initializeBrowserWorker(this.spares.take() ?? this.constructWorker(), workerData, transfer);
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
 * in flight. A launch refills the pool, so a computer destroyed soon after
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
    worker.onerror = (event) => {
      event.preventDefault();
      end();
    };
    worker.postMessage(SPARE_WORKER_RETIRE);
  });
}

export function initializeBrowserWorker(
  worker: Worker, workerData: unknown, transfer: Transferable[] = [],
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
  return new BrowserWorkerHandle(worker);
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

  constructor(worker: Worker) {
    this.worker = worker;
    worker.onmessage = (e: MessageEvent) => {
      for (const h of this.handlers.get("message") ?? []) h(e.data);
    };
    worker.onerror = (e: ErrorEvent) => {
      // Handled here. Otherwise the browser reports it again in whoever owns
      // this realm, where it counts as an error of the realm's own.
      e.preventDefault();
      // A script that does not load gives an event without a text.
      const message = e.message || "The Worker's script did not load";
      for (const h of this.handlers.get("error") ?? []) h(new Error(message));
      // Worker errors are unrecoverable — synthesize an exit event
      if (!this.terminated) {
        this.terminated = true;
        for (const h of this.handlers.get("exit") ?? []) h(1);
      }
    };
  }

  postMessage(message: unknown, transfer?: Transferable[]): void {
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
    // force-terminating anyway. The kernel owns all authoritative process
    // state (kernel worker + shared memory), so hard termination loses
    // nothing. Matches the Node host, whose NodeWorkerHandle.terminate() has
    // always terminated immediately.
    this.worker.terminate();
    if (!this.terminated) {
      this.terminated = true;
      for (const h of this.handlers.get("exit") ?? []) h(0);
    }
    return 0;
  }
}
