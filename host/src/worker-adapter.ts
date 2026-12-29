import type { DirectKernelPreparation } from "./kernel-worker";

export interface WorkerHandle {
  postMessage(message: unknown, transfer?: Transferable[]): void;
  on(event: "message", handler: (message: unknown) => void): void;
  on(event: "error", handler: (error: Error) => void): void;
  on(event: "exit", handler: (code: number) => void): void;
  off(event: "message", handler: (message: unknown) => void): void;
  off(event: "error", handler: (error: Error) => void): void;
  off(event: "exit", handler: (code: number) => void): void;
  off(event: string, handler: (...args: unknown[]) => void): void;
  terminate(): Promise<number>;
}

export interface WorkerAdapter {
  /**
   * Start a Worker with `workerData`. `transfer` moves objects in it (the
   * Worker supervisor's `KernelPortMessage` port) instead of copying them.
   * If this throws, no Worker got `workerData`: whoever owns a memory in it
   * can use that again.
   */
  createWorker(workerData: unknown, transfer?: Transferable[]): WorkerHandle;
  /**
   * In-thread kernel: what the adapter sends each spare Worker it starts, so
   * the spare instantiates its kernel instance before a launch takes it
   * (`DirectPrepareMessage`). Undefined: send nothing.
   */
  setSparePreparation?(preparation: () => DirectKernelPreparation | undefined): void;
}

// --- Mock implementation for testing ---

export class MockWorkerHandle implements WorkerHandle {
  sentMessages: unknown[] = [];
  private messageHandlers: ((msg: unknown) => void)[] = [];
  private errorHandlers: ((err: Error) => void)[] = [];
  private exitHandlers: ((code: number) => void)[] = [];

  postMessage(message: unknown): void {
    this.sentMessages.push(message);
  }

  on(event: "message", handler: (msg: unknown) => void): void;
  on(event: "error", handler: (err: Error) => void): void;
  on(event: "exit", handler: (code: number) => void): void;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  on(event: string, handler: (...args: any[]) => void): void {
    switch (event) {
      case "message":
        this.messageHandlers.push(handler as (msg: unknown) => void);
        break;
      case "error":
        this.errorHandlers.push(handler as (err: Error) => void);
        break;
      case "exit":
        this.exitHandlers.push(handler as (code: number) => void);
        break;
    }
  }

  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  off(event: string, handler: (...args: any[]) => void): void {
    switch (event) {
      case "message": {
        const idx = this.messageHandlers.indexOf(handler as (msg: unknown) => void);
        if (idx >= 0) this.messageHandlers.splice(idx, 1);
        break;
      }
      case "error": {
        const idx = this.errorHandlers.indexOf(handler as (err: Error) => void);
        if (idx >= 0) this.errorHandlers.splice(idx, 1);
        break;
      }
      case "exit": {
        const idx = this.exitHandlers.indexOf(handler as (code: number) => void);
        if (idx >= 0) this.exitHandlers.splice(idx, 1);
        break;
      }
    }
  }

  async terminate(): Promise<number> {
    return 0;
  }

  // --- Test helpers ---

  simulateMessage(msg: unknown): void {
    for (const h of this.messageHandlers) h(msg);
  }

  simulateError(err: Error): void {
    for (const h of this.errorHandlers) h(err);
  }

  simulateExit(code: number): void {
    for (const h of this.exitHandlers) h(code);
  }
}

export class MockWorkerAdapter implements WorkerAdapter {
  lastWorker: MockWorkerHandle | null = null;
  lastWorkerData: unknown = null;
  allWorkers: MockWorkerHandle[] = [];

  createWorker(workerData: unknown): WorkerHandle {
    const handle = new MockWorkerHandle();
    this.lastWorker = handle;
    this.lastWorkerData = workerData;
    this.allWorkers.push(handle);
    return handle;
  }
}
