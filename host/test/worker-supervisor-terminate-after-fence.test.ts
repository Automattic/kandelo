import { describe, expect, it } from "vitest";
import type { WorkerAdapter, WorkerHandle } from "../src/worker-adapter";
import { runWorkerSupervisor, type SupervisorPort } from "../src/worker-supervisor";
import type { KernelToSupervisorMessage, SupervisorToKernelMessage } from "../src/worker-supervisor-protocol";

// [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] On
// JavaScriptCore the supervisor ends a Worker only after the Worker's
// terminal fence (memory_quiescent), which the Worker posts once its
// instances on shared memories are collected. These tests drive the
// supervisor with a fake Worker and check when it calls terminate().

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

function supervise(terminateAfterFence: boolean) {
  const worker = new FakeWorker();
  const adapter: WorkerAdapter = { createWorker: () => worker };
  const fromSupervisor: SupervisorToKernelMessage[] = [];
  let toSupervisor!: (message: KernelToSupervisorMessage) => void;
  const port: SupervisorPort = {
    postMessage: (message) => { fromSupervisor.push(message); },
    onMessage: (handler) => { toSupervisor = handler; },
  };
  runWorkerSupervisor(port, adapter, { terminateAfterFence });
  toSupervisor({ type: "create", id: 7, workerData: {} });
  const terminated = () => fromSupervisor.some((m) => m.type === "terminated" && m.id === 7);
  return { worker, toSupervisor, terminated };
}

// Lets the supervisor's pending promise reactions run.
const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

describe("Worker supervisor terminateAfterFence", () => {
  it("terminates only after the Worker's terminal fence", async () => {
    const { worker, toSupervisor, terminated } = supervise(true);
    toSupervisor({ type: "terminate", id: 7 });
    await settle();
    expect(worker.terminated).toBe(0);
    // A reusable fence keeps the realm for another process: not terminal.
    worker.emit("message", { type: "memory_quiescent", pid: 3, reusable: true });
    await settle();
    expect(worker.terminated).toBe(0);
    worker.emit("message", { type: "memory_quiescent", pid: 3 });
    await settle();
    expect(worker.terminated).toBe(1);
    expect(terminated()).toBe(true);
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
