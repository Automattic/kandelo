import { recordComparisonMemoryShape } from "./process-snapshot-comparator";
import {
  isEngineMemoryRefusal,
  type ProcessMemoryAllocationRequest,
} from "./process-memory";

// Both realms use the same admitted descriptor. Keep this function independent
// of modules and retained generations so its source can enter the worker blob.
function createProcessMemory(request: ProcessMemoryAllocationRequest): WebAssembly.Memory {
  return new WebAssembly.Memory(request.ptrWidth === 8
    ? {
        initial: BigInt(request.initialPages),
        maximum: BigInt(request.maximumPages),
        shared: true,
        address: "i64",
      } as unknown as WebAssembly.MemoryDescriptor
    : {
        initial: request.initialPages,
        maximum: request.maximumPages,
        shared: true,
      });
}

// This function runs in a fresh realm with the constructor supplied as source.
function allocateMemoryWorkerMain(construct: typeof createProcessMemory): void {
  self.onmessage = (event: MessageEvent<ProcessMemoryAllocationRequest>) => {
    let memory: WebAssembly.Memory;
    try {
      memory = construct(event.data);
    } catch (error) {
      self.postMessage({
        error: String(error),
        // Same rule as isEngineMemoryRefusal, which this realm cannot import.
        refused: error instanceof RangeError
          || (error !== null && typeof error !== "object" && typeof error !== "function"),
      });
      return;
    }
    // Clone/transport failures must not be mistaken for constructor exhaustion.
    self.postMessage({ memory });
  };
}

/**
 * WebKit's synchronous Wasm-memory collection can stall the long-lived
 * kernel realm. Construct each fresh address space in a disposable realm;
 * transfer its shared Memory wrapper back before terminating that worker.
 * The session allocator still owns admission, copying and lease retirement.
 */
export class BrowserProcessMemoryFactory {
  private scriptUrl: string | undefined;
  private disposed = false;
  private cancellation: Error | undefined;
  private readonly pending = new Set<(error: Error) => void>();

  constructor(private readonly timeoutMs = 30_000) {}

  allocate(
    request: Readonly<ProcessMemoryAllocationRequest>,
  ): Promise<WebAssembly.Memory> {
    if (this.disposed) {
      return Promise.reject(this.cancellation ?? new Error("Process memory factory is closed"));
    }
    // Copy the admitted constructor arguments before any asynchronous reply.
    // Only this self-contained factory proves the returned native Memory type.
    const descriptor = {
      ptrWidth: request.ptrWidth,
      initialPages: request.initialPages,
      maximumPages: request.maximumPages,
    };
    return new Promise((resolve, reject) => {
      let worker: Worker | undefined;
      let timer: ReturnType<typeof setTimeout> | undefined;
      let finished = false;
      const finish = (
        error?: Error,
        memory?: WebAssembly.Memory,
        retryInOwnerRealm = false,
      ) => {
        if (finished) return;
        finished = true;
        this.pending.delete(cancel);
        if (timer !== undefined) clearTimeout(timer);
        if (worker) {
          worker.onmessage = null;
          worker.onerror = null;
          worker.onmessageerror = null;
          try {
            worker.terminate();
          } catch (terminationError) {
            const failure = terminationError instanceof Error
              ? terminationError : new Error(String(terminationError));
            // Unproven worker retirement must retain its own failure identity,
            // including when a closed admission canceled the allocation.
            error = error ? new AggregateError([error, failure],
              `${error.message}; memory allocation worker termination failed: ${failure.message}`) : failure;
            retryInOwnerRealm = false;
          }
        }
        if (retryInOwnerRealm) {
          try {
            memory = createProcessMemory(descriptor);
            error = undefined;
          } catch (ownerError) {
            // Keep a non-Error engine refusal recognizable as one.
            error = ownerError instanceof Error
              ? ownerError
              : isEngineMemoryRefusal(ownerError)
                ? new RangeError(String(ownerError), { cause: ownerError })
                : new Error(String(ownerError));
          }
        }
        if (!error && memory) {
          try {
            recordComparisonMemoryShape(memory, descriptor.ptrWidth, true, descriptor.maximumPages);
          } catch (metadataError) {
            error = metadataError instanceof Error ? metadataError : new Error(String(metadataError));
          }
        }
        if (error) reject(error);
        else resolve(memory!);
      };
      const cancel = (error: Error) => finish(error);
      this.pending.add(cancel);
      try {
        this.scriptUrl ??= URL.createObjectURL(new Blob([
          `(${allocateMemoryWorkerMain.toString()})(${createProcessMemory.toString()});`,
        ], { type: "application/javascript" }));
        worker = new Worker(this.scriptUrl);
        worker.onmessage = (event: MessageEvent) => {
          if (event.data?.memory instanceof WebAssembly.Memory) {
            finish(undefined, event.data.memory);
          } else {
            const message = typeof event.data?.error === "string"
              ? event.data.error : "Invalid process memory reply";
            const refused = typeof event.data?.error === "string"
              && event.data.refused === true;
            finish(refused ? new RangeError(message) : new Error(message),
              undefined, refused);
          }
        };
        worker.onerror = (event) => finish(new Error(event.message));
        worker.onmessageerror = () => finish(new Error("Cannot receive process memory"));
        timer = setTimeout(() => {
          finish(new Error("Process memory construction timed out"));
        }, this.timeoutMs);
        worker.postMessage(descriptor);
      } catch (error) {
        finish(error instanceof Error ? error : new Error(String(error)));
      }
    });
  }

  dispose(cancellation?: Error): void {
    if (this.disposed) return;
    this.disposed = true;
    // Admitted preparation can resume after disposal and reach allocation.
    // Preserve the exact owner's reason for that late continuation too.
    this.cancellation = cancellation;
    // The destroy owner can carry the closed creator gate's exact refusal.
    const reason = cancellation ?? new Error("Process memory factory was destroyed");
    for (const cancel of this.pending) cancel(reason);
    if (this.scriptUrl !== undefined) URL.revokeObjectURL(this.scriptUrl);
    this.scriptUrl = undefined;
  }
}
