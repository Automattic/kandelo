import { describe, expect, it } from "vitest";
import { MEMORY_GROUP_PROTOCOL } from "../src/generated/abi";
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
// - machine destroy waits until the supervisor's spare Workers have ended;
// - the kernel's messages to a Worker, its init first, reach it on a channel
//   of its own, so no process memory passes through the supervisor.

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
  toSupervisor({ type: "create", id: 7, port: new MessageChannel().port2, direct: { owner: 7, lifeLock: "life-7" } });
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

describe("Worker supervisor grouped attach", () => {
  // A grouped Worker's in-thread identity arrives in `attach`, on a channel
  // unordered with the Worker's own messages.
  function superviseGrouped() {
    const requested: string[] = [];
    const locks = {
      request: async (name: string) => { requested.push(name); },
    } as unknown as LockManager;
    const worker = new FakeWorker();
    let toSupervisor!: (message: KernelToSupervisorMessage) => void;
    runWorkerSupervisor({ postMessage: () => {}, onMessage: (handler) => { toSupervisor = handler; } },
      { createWorker: () => worker }, { locks });
    toSupervisor({ type: "create", id: 7, port: new MessageChannel().port2 });
    return { worker, requested, attach: () =>
      toSupervisor({ type: "attach", id: 7, direct: { owner: 9, lifeLock: "life-9" } }) };
  }

  it("watches the life lock whichever of attach and the Worker's hold comes first", () => {
    const attachFirst = superviseGrouped();
    attachFirst.attach();
    expect(attachFirst.requested).toEqual([]);
    attachFirst.worker.emit("message", { type: "kandelo_life_lock_held" });
    expect(attachFirst.requested).toEqual(["life-9"]);

    const holdFirst = superviseGrouped();
    holdFirst.worker.emit("message", { type: "kandelo_life_lock_held" });
    expect(holdFirst.requested).toEqual([]);
    holdFirst.attach();
    expect(holdFirst.requested).toEqual(["life-9"]);
  });

  it("sends attach before the grouped launch and for no other message", () => {
    const sent: KernelToSupervisorMessage[] = [];
    const adapter = new SupervisedWorkerAdapter({ postMessage: (message) => { sent.push(message); }, onMessage: () => {} });
    const { prepare, launch } = MEMORY_GROUP_PROTOCOL.retirement_control.worker_messages;
    const handle = adapter.createWorker({ type: prepare });
    try {
      handle.postMessage({ type: "other", init: { direct: { owner: 9, lifeLock: "life-9" } } });
      handle.postMessage({ type: launch, init: { direct: { owner: 9, lifeLock: "life-9", pid: 3 } } });
      expect(sent.map((message) => message.type)).toEqual(["create", "attach"]);
      expect(sent[0]).toMatchObject({ direct: undefined });
      expect(sent[1]).toEqual({ type: "attach", id: 1, direct: { owner: 9, lifeLock: "life-9" } });
    } finally {
      (sent[0] as { port: MessagePort }).port.close();
    }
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

function memoriesIn(value: unknown, depth = 0): number {
  if (value instanceof WebAssembly.Memory) return 1;
  if (value === null || typeof value !== "object" || depth > 6 || ArrayBuffer.isView(value)) return 0;
  return Object.values(value).reduce((sum: number, item) => sum + memoriesIn(item, depth + 1), 0);
}

describe("Worker supervisor kernel channel", () => {
  it("gives each Worker its own channel from the kernel, so the supervisor never receives a process memory", async () => {
    const created: { data: unknown; transfer: Transferable[] | undefined }[] = [];
    const worker = new FakeWorker();
    const adapter: WorkerAdapter = {
      createWorker: (data, transfer) => { created.push({ data, transfer }); return worker; },
    };
    // Join the kernel's adapter to the supervisor through a real channel, so
    // every message is structured-cloned as between the two Workers.
    const link = new MessageChannel();
    const seenBySupervisor: unknown[] = [];
    runWorkerSupervisor({
      postMessage: (message, transfer) => link.port2.postMessage(message, transfer ?? []),
      onMessage: (handler) => {
        link.port2.onmessage = (event: MessageEvent) => {
          seenBySupervisor.push(event.data);
          handler(event.data as KernelToSupervisorMessage);
        };
      },
    }, adapter);
    const kernelAdapter = new SupervisedWorkerAdapter({
      postMessage: (message, transfer) => link.port1.postMessage(message, transfer ?? []),
      onMessage: (handler) => {
        link.port1.onmessage = (event: MessageEvent) => handler(event.data as SupervisorToKernelMessage);
      },
    });
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 2, shared: true });
    const handle = kernelAdapter.createWorker({ type: "centralized_init", pid: 3, memory });
    const fromKernel: unknown[] = [];
    try {
      for (let turn = 0; turn < 100 && created.length === 0; turn++) await settle();
      expect(created).toHaveLength(1);
      const bootstrap = created[0].data as { type: string; port: MessagePort };
      expect(bootstrap.type).toBe("kandelo_kernel_port");
      expect(created[0].transfer).toEqual([bootstrap.port]);
      bootstrap.port.onmessage = (event: MessageEvent) => fromKernel.push(event.data);
      handle.postMessage({ type: "grouped_launch", memory });
      for (let turn = 0; turn < 100 && fromKernel.length < 2; turn++) await settle();
      // The init, then the later message, in order, each with its memory.
      expect(fromKernel.map((m) => (m as { type: string }).type)).toEqual(["centralized_init", "grouped_launch"]);
      expect(fromKernel.map(memoriesIn)).toEqual([1, 1]);
      expect(seenBySupervisor.map(memoriesIn)).toEqual(seenBySupervisor.map(() => 0));

      // The Worker's own messages still come back through the supervisor.
      const toKernel: unknown[] = [];
      handle.on("message", (message) => toKernel.push(message));
      worker.emit("message", { type: "ready", pid: 3 });
      for (let turn = 0; turn < 100 && toKernel.length === 0; turn++) await settle();
      expect(toKernel).toEqual([{ type: "ready", pid: 3 }]);
      bootstrap.port.close();
    } finally {
      link.port1.close();
      link.port2.close();
    }
  });
});

describe("Worker supervisor relay", () => {
  it("transfers a Worker's MessagePorts and own buffers on to the kernel", () => {
    const worker = new FakeWorker();
    const adapter: WorkerAdapter = { createWorker: () => worker };
    const relayed: { message: SupervisorToKernelMessage; transfer: Transferable[] }[] = [];
    let toSupervisor!: (message: KernelToSupervisorMessage) => void;
    runWorkerSupervisor({
      postMessage: (message, transfer) => { relayed.push({ message, transfer: transfer ?? [] }); },
      onMessage: (handler) => { toSupervisor = handler; },
    }, adapter);
    toSupervisor({ type: "create", id: 7, port: new MessageChannel().port2 });
    // A port can only be transferred: relayed without it in the transfer
    // list, posting the message would throw DataCloneError.
    const { port1, port2 } = new MessageChannel();
    const bytes = new ArrayBuffer(8);
    const response = new SharedArrayBuffer(8);
    worker.emit("message", { type: "fork_resume_connect", port: port2, response, bytes });
    const message = relayed.find((entry) => entry.message.type === "message");
    expect(message?.transfer).toEqual(expect.arrayContaining([port2, bytes]));
    expect(message?.transfer).not.toContain(response);
    expect(message?.transfer).toHaveLength(2);
    port1.close();
    port2.close();
  });
});
