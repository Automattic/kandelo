import { describe, expect, it } from "vitest";
import type { WorkerAdapter, WorkerHandle } from "../src/worker-adapter";
import { runWorkerSupervisor, type SupervisorPort } from "../src/worker-supervisor";
import { SupervisedWorkerAdapter } from "../src/supervised-worker-adapter";
import type { KernelToSupervisorMessage, SupervisorToKernelMessage } from "../src/worker-supervisor-protocol";

// The Worker supervisor's lifecycle, driven with fake Workers:
// - [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] on
//   JavaScriptCore it answers the kernel at the Worker's terminal fence
//   (memory_quiescent) but ends the Worker only after its
//   kandelo_instances_drained, which follows once the Worker's instances on
//   shared memories are collected;
// - machine destroy waits until the supervisor's spare Workers have ended.

class FakeWorker implements WorkerHandle {
  terminated = 0;
  readonly #handlers = new Map<string, ((value: never) => void)[]>();
  postMessage(): void {}
  on(event: string, handler: (value: never) => void): void {
    this.#handlers.set(event, [...(this.#handlers.get(event) ?? []), handler]);
  }
  off(): void {}
  emit(event: "message" | "exit", value: unknown): void {
    for (const handler of this.#handlers.get(event) ?? []) handler(value as never);
  }
  async terminate(): Promise<number> {
    this.terminated++;
    this.emit("exit", 1);
    return 1;
  }
}

function supervise(terminateAfterFence: boolean, locks?: LockManager) {
  const worker = new FakeWorker();
  const adapter: WorkerAdapter = { createWorker: () => worker };
  const fromSupervisor: SupervisorToKernelMessage[] = [];
  let toSupervisor!: (message: KernelToSupervisorMessage) => void;
  const port: SupervisorPort = {
    postMessage: (message) => { fromSupervisor.push(message); },
    onMessage: (handler) => { toSupervisor = handler; },
  };
  runWorkerSupervisor(port, adapter, { terminateAfterFence, locks });
  toSupervisor({ type: "create", id: 7, workerData: {}, direct: { owner: 7, lifeLock: "life-7" } });
  const terminated = () => fromSupervisor.some((m) => m.type === "terminated" && m.id === 7);
  return { worker, toSupervisor, terminated, fromSupervisor };
}

// Lets the supervisor's pending promise reactions run.
const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

describe("Worker supervisor terminateAfterFence", () => {
  it("answers after the fence once the Worker's activation returned, and ends it after its drain", async () => {
    // The Worker's life lock is granted to the supervisor when the
    // activation returns; the fence follows, then the drain.
    let grant!: () => void;
    const locks = {
      request: (_name: string, callback: () => void) =>
        new Promise<void>((resolve) => { grant = () => { callback(); resolve(); }; }),
    } as unknown as LockManager;
    const { worker, toSupervisor, terminated } = supervise(true, locks);
    worker.emit("message", { type: "kandelo_life_lock_held" });
    grant();
    toSupervisor({ type: "terminate", id: 7 });
    await settle();
    expect(terminated()).toBe(false);
    expect(worker.terminated).toBe(0);
    // A reusable fence keeps the realm for another process: not terminal.
    worker.emit("message", { type: "memory_quiescent", pid: 3, reusable: true });
    await settle();
    expect(worker.terminated).toBe(0);
    worker.emit("message", { type: "memory_quiescent", pid: 3 });
    await settle();
    expect(terminated()).toBe(true);
    expect(worker.terminated).toBe(0);
    worker.emit("message", { type: "kandelo_instances_drained" });
    await settle();
    expect(worker.terminated).toBe(1);
  });

  it("never relays the drain message to the kernel", async () => {
    const { worker, fromSupervisor } = supervise(true);
    worker.emit("message", { type: "kandelo_instances_drained" });
    worker.emit("message", { type: "memory_quiescent", pid: 3 });
    await settle();
    expect(fromSupervisor).toEqual([
      { type: "message", id: 7, message: { type: "memory_quiescent", pid: 3 } },
    ]);
  });

  it("answers at once for a Worker still in its activation, and ends it after its drain", async () => {
    const { worker, toSupervisor, terminated } = supervise(true);
    toSupervisor({ type: "terminate", id: 7 });
    await settle();
    // It may be running guest code that never returns.
    expect(terminated()).toBe(true);
    expect(worker.terminated).toBe(0);
    worker.emit("message", { type: "memory_quiescent", pid: 3 });
    await settle();
    expect(worker.terminated).toBe(0);
    worker.emit("message", { type: "kandelo_instances_drained" });
    await settle();
    expect(worker.terminated).toBe(1);
  });

  it("does not wait for a fence from a Worker that already ended", async () => {
    const { worker, toSupervisor, terminated } = supervise(true);
    worker.emit("exit", 0);
    toSupervisor({ type: "terminate", id: 7 });
    await settle();
    expect(terminated()).toBe(true);
  });

  it("terminates at once without the option", async () => {
    const { worker, toSupervisor, terminated } = supervise(false);
    toSupervisor({ type: "terminate", id: 7 });
    await settle();
    expect(worker.terminated).toBe(1);
    expect(terminated()).toBe(true);
  });
});

describe("Worker supervisor spare disposal", () => {
  it("resolves the kernel's dispose only once the spares have ended", async () => {
    let endSpares!: () => void;
    const adapter = {
      createWorker: () => new FakeWorker(),
      dispose: () => new Promise<void>((resolve) => { endSpares = resolve; }),
    };
    // Join the kernel's adapter to the supervisor through one in-memory channel.
    let toKernel!: (message: SupervisorToKernelMessage) => void;
    let toSupervisor!: (message: KernelToSupervisorMessage) => void;
    runWorkerSupervisor({
      postMessage: (message) => queueMicrotask(() => toKernel(message)),
      onMessage: (handler) => { toSupervisor = handler; },
    }, adapter);
    const kernelAdapter = new SupervisedWorkerAdapter({
      postMessage: (message) => queueMicrotask(() => toSupervisor(message)),
      onMessage: (handler) => { toKernel = handler; },
    });
    let disposed = false;
    const disposal = kernelAdapter.dispose().then(() => { disposed = true; });
    expect(kernelAdapter.dispose()).toBe(kernelAdapter.dispose());
    await settle();
    expect(disposed).toBe(false);
    endSpares();
    await disposal;
    expect(disposed).toBe(true);
  });
});
