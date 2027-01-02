import { describe, expect, it } from "vitest";
import type { WorkerAdapter, WorkerHandle } from "../src/shared/worker-adapter";
import { runWorkerSupervisor, type SupervisorPort } from "../src/supervisor/supervisor";
import { SupervisedWorkerAdapter } from "../src/kernel/supervised-worker-adapter";
import { createWorkerBeginning, giveUpWorkerThatNeverBegan } from "../src/supervisor/life-lock";
import type { KernelToSupervisorMessage, SupervisorToKernelMessage } from "../src/supervisor/protocol";

// The Worker supervisor's lifecycle, driven with fake Workers:
// - [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] on
//   JavaScriptCore it answers the kernel at the Worker's terminal fence
//   (memory_quiescent) but ends the Worker only after its
//   kandelo_instances_drained, which follows once the Worker's instances on
//   shared memories are collected;
// - computer destroy waits until the supervisor's spare Workers have ended;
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
  emit(event: "message" | "error" | "exit", value: unknown): void {
    for (const handler of this.#handlers.get(event) ?? []) handler(value as never);
  }
  async terminate(): Promise<number> {
    this.terminated++;
    this.emit("exit", 1);
    return 1;
  }
}

function supervise(terminateAfterFence: boolean, locks?: LockManager) {
  const beginning = createWorkerBeginning();
  const worker = new FakeWorker();
  const adapter: WorkerAdapter = { createWorker: () => worker };
  const fromSupervisor: SupervisorToKernelMessage[] = [];
  let toSupervisor!: (message: KernelToSupervisorMessage) => void;
  const port: SupervisorPort = {
    postMessage: (message) => { fromSupervisor.push(message); },
    onMessage: (handler) => { toSupervisor = handler; },
  };
  runWorkerSupervisor(port, adapter, { terminateAfterFence, locks });
  toSupervisor({ type: "create", id: 7, port: new MessageChannel().port2, direct: { owner: 7, lifeLock: "life-7", beginning } });
  const terminated = () => fromSupervisor.some((m) => m.type === "terminated" && m.id === 7);
  return { worker, toSupervisor, terminated, fromSupervisor, beginning };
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

describe("a Worker that fails", () => {
  const kinds = (messages: SupervisorToKernelMessage[]) => messages.map((message) => message.type);

  it.each([
    ["failed", "error", new Error("Worker initialization failure: EMFILE"), "Worker initialization failure: EMFILE"],
    ["ended", "exit", 1, "The Worker ended before it began (exit code 1)"],
  ] as const)("was refused if it %s before it began, and can never begin", (_how, event, value, message) => {
    const { worker, fromSupervisor, beginning } = supervise(false);
    worker.emit(event, value);
    worker.emit("exit", 1);
    expect(fromSupervisor).toEqual([expect.objectContaining({ type: "refused", id: 7, message })]);
    expect(Atomics.compareExchange(beginning, 0, 0, 1)).not.toBe(0);
    expect(worker.terminated).toBe(event === "error" ? 1 : 0);
  });

  it("that was given up tells its owner once, whatever it still sends", async () => {
    const worker = new FakeWorker();
    let toKernel!: (message: SupervisorToKernelMessage) => void, toSupervisor!: (message: KernelToSupervisorMessage) => void;
    runWorkerSupervisor({
      postMessage: (message) => queueMicrotask(() => toKernel(message)), onMessage: (handler) => { toSupervisor = handler; },
    }, { createWorker: () => worker });
    const kernelAdapter = new SupervisedWorkerAdapter({
      postMessage: (message) => queueMicrotask(() => toSupervisor(message)), onMessage: (handler) => { toKernel = handler; },
    });
    const handle = kernelAdapter.createWorker({
      type: "centralized_init", pid: 3, direct: { owner: 7, lifeLock: "life-7", beginning: createWorkerBeginning() },
    });
    const heard: unknown[] = [];
    handle.on("error", (error) => heard.push(error.message));
    handle.on("exit", (code) => heard.push(code));
    handle.on("message", (message) => heard.push(message));
    await settle();
    worker.emit("error", new Error("the script did not load"));
    worker.emit("message", { type: "memory_quiescent", pid: 3 });
    worker.emit("exit", 1);
    await settle();
    expect(heard).toEqual(["the script did not load"]);
  });

  // An engine may deliver a Worker's error before a message that it sent earlier.
  it("crashed if it had begun, although nobody heard of it yet", () => {
    const asked: string[] = [];
    const locks = { request: (name: string) => { asked.push(name); return new Promise(() => {}); } } as unknown as LockManager;
    const { worker, fromSupervisor, beginning } = supervise(false, locks);
    Atomics.store(beginning, 0, 1);
    worker.emit("error", new Error("crash"));
    expect(kinds(fromSupervisor)).toEqual(["error", "exit"]);
    // Its life lock tells when it can no longer have the boot area.
    expect(asked).toEqual(["life-7"]);
    worker.emit("message", { type: "kandelo_life_lock_held" });
    expect(asked).toHaveLength(1);
    expect(giveUpWorkerThatNeverBegan(beginning)).toBe(false);
  });

  // In a browser it lives on after an error.
  it.each([false, true])("is ended after a crash, on JavaScriptCore once its instances are gone (%s)", async (afterFence) => {
    const { worker, beginning } = supervise(afterFence);
    Atomics.store(beginning, 0, 1);
    worker.emit("error", new Error("crash"));
    await settle();
    expect(worker.terminated).toBe(afterFence ? 0 : 1);
    worker.emit("message", { type: "kandelo_instances_drained" });
    await settle();
    expect(worker.terminated).toBe(1);
  });

  it("is no refusal if the kernel had asked for its end", async () => {
    const { worker, toSupervisor, fromSupervisor } = supervise(false);
    toSupervisor({ type: "terminate", id: 7 });
    await settle();
    expect(worker.terminated).toBe(1);
    expect(kinds(fromSupervisor)).toEqual(["exit", "terminated"]);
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
