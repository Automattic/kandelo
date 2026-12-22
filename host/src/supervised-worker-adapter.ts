// The kernel Worker's WorkerAdapter for Workers the Worker supervisor owns
// (host/src/worker-supervisor.ts). createWorker stays synchronous: it asks
// the supervisor for the Worker and returns a handle. What the kernel posts
// to the Worker, its init first, goes over a channel of the Worker's own
// whose other end the supervisor hands to the Worker, so the supervisor
// never receives a process memory (`KernelPortMessage`). The Worker's
// messages, errors and exit come back over the one channel to the
// supervisor, in the order the supervisor saw them.
// docs/in-thread-kernel.md "The Worker supervisor".
//
// WHY JavaScript: Worker management on the JavaScript hosts (Implementation
// Language Contract).

import { MEMORY_GROUP_PROTOCOL } from "./generated/abi";
import type { WorkerAdapter, WorkerHandle } from "./worker-adapter";
import type { DirectKernelPreparation } from "./kernel-worker";
import type {
  KernelToSupervisorMessage,
  SupervisedWorkerDirect,
  SupervisorToKernelMessage,
} from "./worker-supervisor-protocol";

const GROUPED_LAUNCH = MEMORY_GROUP_PROTOCOL.retirement_control.worker_messages.launch;

/** The kernel Worker's end of its channel to the supervisor. */
export interface KernelSupervisorPort {
  postMessage(message: KernelToSupervisorMessage, transfer?: Transferable[]): void;
  onMessage(handler: (message: SupervisorToKernelMessage) => void): void;
}

type Handler = (...args: never[]) => void;

/** The in-thread kernel identity in a process or thread init (`direct`). */
function supervisedDirect(workerData: unknown): SupervisedWorkerDirect | undefined {
  const direct = (workerData as { direct?: { owner?: unknown; lifeLock?: unknown } } | null)?.direct;
  if (typeof direct?.owner !== "number" || typeof direct.lifeLock !== "string") return undefined;
  return { owner: direct.owner, lifeLock: direct.lifeLock };
}

/**
 * The identity in a grouped launch's init. A grouped Worker is created with
 * a memory-free preparation, so this is where its `direct` first appears.
 */
function launchedDirect(message: unknown): SupervisedWorkerDirect | undefined {
  const launch = message as { type?: unknown; init?: unknown } | null;
  return launch?.type === GROUPED_LAUNCH ? supervisedDirect(launch.init) : undefined;
}

export class SupervisedWorkerAdapter implements WorkerAdapter {
  readonly #port: KernelSupervisorPort;
  readonly #handles = new Map<number, SupervisedWorkerHandle>();
  #nextId = 0;
  #preparation: (() => DirectKernelPreparation | undefined) | undefined;
  #preparedKernelId: number | undefined;
  #injectedVforkStartFailure = false;
  #disposal: Promise<void> | undefined;
  #disposed: (() => void) | undefined;

  constructor(port: KernelSupervisorPort) {
    this.#port = port;
    port.onMessage((message) => {
      if (message.type === "disposed") {
        this.#disposed?.();
        this.#disposed = undefined;
        return;
      }
      const handle = this.#handles.get(message.id);
      if (handle === undefined) return;
      if (message.type === "terminated" || message.type === "exit") {
        // A handle is forgotten once its Worker is gone and no terminate is
        // outstanding.
        if (message.type === "terminated" || !handle.terminating) this.#handles.delete(message.id);
      }
      handle.receive(message);
    });
  }

  createWorker(workerData: unknown): WorkerHandle {
    // Test-only fault boundary at the adapter the kernel Worker calls: the
    // one-shot throw occurs exactly where Worker creation can fail
    // synchronously after vfork has crossed child_may_access_memory.
    if (
      (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env
        ?.KANDELO_TEST_VFORK_WORKER_START_FAILURE === "once"
      && !this.#injectedVforkStartFailure
      && (workerData as { forkMode?: unknown } | null)?.forkMode === 1
    ) {
      this.#injectedVforkStartFailure = true;
      throw new Error("injected vfork Worker constructor failure");
    }
    this.#sendPreparation();
    const id = ++this.#nextId;
    const direct = supervisedDirect(workerData);
    const channel = new MessageChannel();
    try {
      // Structured clone runs here, synchronously: an init that cannot be
      // cloned throws to the caller, as a direct Worker post does. The init
      // waits on the channel until the Worker reads it.
      channel.port1.postMessage(workerData);
    } catch (error) {
      channel.port1.close();
      channel.port2.close();
      throw error;
    }
    this.#port.postMessage({ type: "create", id, port: channel.port2, direct }, [channel.port2]);
    const handle = new SupervisedWorkerHandle(this.#port, id, channel.port1);
    this.#handles.set(id, handle);
    return handle;
  }

  setSparePreparation(preparation: () => DirectKernelPreparation | undefined): void {
    this.#preparation = preparation;
  }

  /**
   * End the supervisor's spare Workers; resolves once each has ended.
   * Launched Workers keep their own owners.
   */
  dispose(): Promise<void> {
    if (this.#disposal === undefined) {
      this.#disposal = new Promise((resolve) => { this.#disposed = resolve; });
      this.#port.postMessage({ type: "dispose" });
    }
    return this.#disposal;
  }

  /** The supervisor's spares and lock observer need the kernel's preparation. */
  #sendPreparation(): void {
    const preparation = this.#preparation?.();
    if (preparation === undefined || preparation.kernelId === this.#preparedKernelId) return;
    this.#port.postMessage({ type: "prepare", preparation });
    this.#preparedKernelId = preparation.kernelId;
  }
}

export class SupervisedWorkerHandle implements WorkerHandle {
  readonly #port: KernelSupervisorPort;
  readonly #id: number;
  /** The kernel's end of the Worker's own channel. */
  readonly #worker: MessagePort;
  readonly #handlers = new Map<string, Set<Handler>>();
  #exitCode: number | undefined;
  #termination: Promise<number> | null = null;
  #resolveTermination: ((code: number) => void) | null = null;
  terminating = false;

  constructor(port: KernelSupervisorPort, id: number, worker: MessagePort) {
    this.#port = port;
    this.#id = id;
    this.#worker = worker;
  }

  postMessage(message: unknown, transfer: Transferable[] = []): void {
    if (this.#exitCode !== undefined) return;
    // The supervisor must know which kernel lock owner this Worker is before
    // it can end the Worker safely or notice that it died holding the lock.
    const direct = launchedDirect(message);
    if (direct !== undefined) this.#port.postMessage({ type: "attach", id: this.#id, direct });
    this.#worker.postMessage(message, transfer);
  }

  on(event: "message", handler: (message: unknown) => void): void;
  on(event: "error", handler: (error: Error) => void): void;
  on(event: "exit", handler: (code: number) => void): void;
  on(event: string, handler: Handler): void {
    let set = this.#handlers.get(event);
    if (set === undefined) this.#handlers.set(event, set = new Set());
    set.add(handler);
  }

  off(event: string, handler: Handler): void {
    this.#handlers.get(event)?.delete(handler);
  }

  terminate(): Promise<number> {
    if (this.#termination !== null) return this.#termination;
    if (this.#exitCode !== undefined && !this.terminating) {
      return this.#termination = Promise.resolve(this.#exitCode);
    }
    this.terminating = true;
    this.#termination = new Promise((resolve) => { this.#resolveTermination = resolve; });
    this.#port.postMessage({ type: "terminate", id: this.#id });
    return this.#termination;
  }

  /** @internal A supervisor message for this Worker. */
  receive(message: SupervisorToKernelMessage): void {
    switch (message.type) {
      case "message":
        this.#emit("message", message.message);
        return;
      case "error": {
        const error = new Error(message.message);
        if (message.name !== undefined) error.name = message.name;
        if (message.stack !== undefined) error.stack = message.stack;
        this.#emit("error", error);
        return;
      }
      case "exit":
        this.#exitCode = message.code;
        this.#worker.close();
        this.#emit("exit", message.code);
        return;
      case "terminated":
        this.#exitCode ??= message.code;
        this.#worker.close();
        this.#resolveTermination?.(message.code);
        this.#resolveTermination = null;
        return;
    }
  }

  #emit(event: string, value: unknown): void {
    for (const handler of [...(this.#handlers.get(event) ?? [])]) {
      (handler as (value: unknown) => void)(value);
    }
  }
}
