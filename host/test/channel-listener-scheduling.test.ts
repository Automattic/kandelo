import { afterEach, describe, expect, it, vi } from "vitest";
import {
  createCentralizedKernelWorkerTestDouble,
} from "../src/kernel-worker";
import {
  ABI_SYSCALLS,
  CHANNEL_REQUEST,
  CHANNEL_STATUS_COMPLETE,
  CHANNEL_STATUS_IDLE,
  CHANNEL_STATUS_PENDING,
  CH_STATUS,
  CH_SYSCALL,
} from "../src/generated/abi";
import { installKernelWorkerTestScratch } from "./kernel-worker-test-scratch";
import { mockChannels } from "./support/mock-channels";
import { reportAnswers } from "./support/ended-processes";

describe("browser channel-listener scheduling", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("defers every batch-1 relisten through setImmediate, not queueMicrotask", () => {
    const tasks = controlTaskQueues();
    const { worker, channel } = createScheduler();
    const waitAsync = vi.spyOn(Atomics, "waitAsync").mockReturnValue({
      async: true,
      value: new Promise<"ok">(() => {}),
    } as any);

    worker.relistenChannel(channel);

    expect(worker.relistenBatchSize).toBe(1);
    expect(tasks.setImmediate).toHaveBeenCalledOnce();
    expect(tasks.queueMicrotask).not.toHaveBeenCalled();
    expect(waitAsync).not.toHaveBeenCalled();

    tasks.runNextImmediate();
    expect(waitAsync).toHaveBeenCalledOnce();
  });

  it("defers an already-pending batch-1 dispatch", () => {
    const tasks = controlTaskQueues();
    const { handleChannel, worker, channel } =
      createScheduler(CHANNEL_STATUS_PENDING);

    worker.listenOnChannel(channel);

    expect(tasks.setImmediate).toHaveBeenCalledOnce();
    expect(tasks.queueMicrotask).not.toHaveBeenCalled();
    expect(handleChannel).not.toHaveBeenCalled();

    tasks.runNextImmediate();
    expect(handleChannel).toHaveBeenCalledOnce();
    expect(Atomics.load(
      channel.i32View,
      CH_STATUS / Int32Array.BYTES_PER_ELEMENT,
    )).toBe(CHANNEL_STATUS_COMPLETE);
  });

  it("dispatches a ready channel in the scheduled relisten task", () => {
    const tasks = controlTaskQueues();
    const { handleChannel, worker, channel } =
      createScheduler(CHANNEL_STATUS_PENDING);

    worker.relistenChannel(channel);
    expect(tasks.setImmediate).toHaveBeenCalledOnce();
    expect(handleChannel).not.toHaveBeenCalled();

    tasks.runNextImmediate();
    expect(handleChannel).toHaveBeenCalledOnce();
    expect(Atomics.load(
      channel.i32View,
      CH_STATUS / Int32Array.BYTES_PER_ELEMENT,
    )).toBe(CHANNEL_STATUS_COMPLETE);
  });

  it("still schedules a task when a native wait finds a pending channel", async () => {
    const tasks = controlTaskQueues();
    const { handleChannel, worker, channel } = createScheduler();
    let wake!: (value: "ok") => void;
    const waited = new Promise<"ok">((resolve) => {
      wake = resolve;
    });
    vi.spyOn(Atomics, "waitAsync").mockReturnValueOnce({ async: true, value: waited });

    worker.relistenChannel(channel);
    tasks.runNextImmediate();
    expect(tasks.setImmediate).toHaveBeenCalledOnce();

    Atomics.store(
      channel.i32View,
      CH_STATUS / Int32Array.BYTES_PER_ELEMENT,
      CHANNEL_STATUS_PENDING,
    );
    wake("ok");

    await vi.waitFor(() => expect(tasks.setImmediate).toHaveBeenCalledTimes(2));
    expect(handleChannel).not.toHaveBeenCalled();
    tasks.runNextImmediate();
    expect(handleChannel).toHaveBeenCalledOnce();
  });

  it("arms Atomics.waitAsync for an idle channel instead of polling", async () => {
    const tasks = controlTaskQueues();
    const { worker, channel } = createScheduler(CHANNEL_STATUS_IDLE);
    let wake!: (value: "ok") => void;
    const waited = new Promise<"ok">((resolve) => {
      wake = resolve;
    });
    let observeRearm!: () => void;
    const rearmed = new Promise<void>((resolve) => {
      observeRearm = resolve;
    });
    const waitAsync = vi.spyOn(Atomics, "waitAsync")
      .mockReturnValueOnce({
        async: true,
        value: waited,
      } as any)
      .mockImplementationOnce(() => {
        observeRearm();
        return {
          async: true,
          value: new Promise<"ok">(() => {}),
        } as any;
      });

    worker.listenOnChannel(channel);
    expect(waitAsync).toHaveBeenCalledOnce();
    // The listener retains only its exact physical word, rather than a view
    // spanning the rest of the process. Assert the target, not view identity.
    const [word, index, expected] = waitAsync.mock.calls[0];
    expect(word.buffer).toBe(channel.memory.buffer);
    expect(word.byteOffset).toBe(channel.channelOffset + CH_STATUS);
    expect(word.length).toBe(1);
    expect(index).toBe(0);
    expect(expected).toBe(CHANNEL_STATUS_IDLE);
    expect(tasks.setImmediate).not.toHaveBeenCalled();
    expect(tasks.queueMicrotask).not.toHaveBeenCalled();

    wake("ok");
    await rearmed;

    expect(waitAsync).toHaveBeenCalledTimes(2);
  });

  // A program marks its request and only then wakes the host, so the wake can
  // come when the request is already served. No request may be lost to that.
  it.each(["before the answer", "after the answer"])("finds the next request if a wake for the last one comes late, %s", async (late) => {
    const tasks = controlTaskQueues(), listeners: Array<(value: "ok") => void> = [];
    tasks.queueMicrotask.mockRestore();
    const turn = () => new Promise<void>((resolve) => { process.nextTick(resolve); });
    vi.spyOn(Atomics, "waitAsync").mockImplementation((() => ({
      async: true, value: new Promise<"ok">((resolve) => { listeners.push(resolve); }),
    })) as any);
    const wake = async () => {
      for (const listener of listeners.splice(0)) listener("ok");
      await turn();
    };
    const { handleChannel, worker, channel, answer } = createScheduler(CHANNEL_STATUS_PENDING, () => CHANNEL_REQUEST.left.waits);
    const mark = (status: number) => { Atomics.store(channel.i32View, CH_STATUS / Int32Array.BYTES_PER_ELEMENT, status); };

    worker.listenOnChannel(channel);
    tasks.runNextImmediate();
    expect(handleChannel).toHaveBeenCalledOnce();
    const whileItWaits = listeners.length;
    if (late === "before the answer") await wake();
    answer(channel.pid, channel.pid, 0);
    worker.testAuthority.drainWakeupEventsForTest();
    await turn();
    if (late === "after the answer") await wake();
    tasks.runAllImmediates();
    await turn();

    mark(CHANNEL_STATUS_IDLE);
    mark(CHANNEL_STATUS_PENDING);
    await wake();
    tasks.runAllImmediates();
    await turn();
    expect(handleChannel).toHaveBeenCalledTimes(2);
    expect(whileItWaits, "nobody listens while the call waits").toBe(0);
  });

  it("listens again if a dispatch finds that its request has an answer", () => {
    const tasks = controlTaskQueues();
    const waitAsync = vi.spyOn(Atomics, "waitAsync").mockReturnValue({ async: true, value: new Promise<"ok">(() => {}) } as any);
    const { handleChannel, worker, channel } = createScheduler(CHANNEL_STATUS_PENDING);

    worker.listenOnChannel(channel);
    Atomics.store(channel.i32View, CH_STATUS / Int32Array.BYTES_PER_ELEMENT, CHANNEL_STATUS_COMPLETE);
    tasks.runAllImmediates();

    expect(handleChannel).not.toHaveBeenCalled();
    expect(waitAsync).toHaveBeenCalledOnce();
  });

  it("drops an already-pending dispatch when exec replaces its channel", () => {
    const tasks = controlTaskQueues();
    const { handleChannel, worker, channel } =
      createScheduler(CHANNEL_STATUS_PENDING);

    worker.listenOnChannel(channel);

    const replacementMemory = createMemory();
    const replacement = createChannel(channel.pid, replacementMemory);
    worker.processes.set(channel.pid, {
      pid: channel.pid,
      memory: replacementMemory, source: replacementMemory,
      channels: [replacement],
    });
    worker.activeChannels = [replacement];
    tasks.runNextImmediate();

    expect(handleChannel).not.toHaveBeenCalled();
  });

  it("makes a queued relisten a no-op after unregister", () => {
    const tasks = controlTaskQueues();
    const { worker, channel } = createScheduler(CHANNEL_STATUS_IDLE);
    const waitAsync = vi.spyOn(Atomics, "waitAsync");

    worker.relistenChannel(channel);
    worker.processes.delete(channel.pid);
    worker.activeChannels = [];
    tasks.runNextImmediate();

    expect(waitAsync).not.toHaveBeenCalled();
  });
});

function createScheduler(
  status = CHANNEL_STATUS_IDLE, serve: Parameters<typeof mockChannels>[1] = ({ pid }) => [pid, 0],
): {
  worker: any;
  channel: any;
  answer: ReturnType<typeof reportAnswers>;
  handleChannel: ReturnType<typeof vi.fn>;
} {
  const pid = 7;
  const memory = createMemory();
  const channel = createChannel(pid, memory);
  Atomics.store(channel.i32View, CH_STATUS / Int32Array.BYTES_PER_ELEMENT, status);
  new DataView(memory.buffer).setUint32(
    CH_SYSCALL,
    ABI_SYSCALLS.Getpid,
    true,
  );
  const kernelMemory = new WebAssembly.Memory({ initial: 2, maximum: 2 });
  const channels = mockChannels(() => memory, serve), { exports } = channels;
  const handleChannel = vi.spyOn(exports, "kernel_channel_request");
  const kernelExports: Record<string, any> = { ...exports, kernel_wait_next_timeout_ns: vi.fn(() => -1n) };
  const answer = reportAnswers(kernelExports, kernelMemory, channels.answer);
  const worker = Object.assign(createCentralizedKernelWorkerTestDouble(), {
    processes: new Map([[pid, { pid, execGeneration: 0n, memory, source: memory, channels: [channel] }]]),
    activeChannels: [channel],
    relistenBatchSize: 1,
    relistenCount: 0,
  });
  installKernelWorkerTestScratch(
    worker,
    kernelMemory,
    128,
    4,
    {
      kernelExports,
    },
  );
  return { handleChannel, worker, channel, answer };
}

function createMemory(): WebAssembly.Memory {
  return new WebAssembly.Memory({ initial: 2, maximum: 2, shared: true });
}

function createChannel(pid: number, memory: WebAssembly.Memory): any {
  return {
    source: memory,
    pid,
    memory,
    channelOffset: 0,
    i32View: new Int32Array(memory.buffer),
  };
}

function controlTaskQueues(): {
  setImmediate: ReturnType<typeof vi.spyOn>;
  queueMicrotask: ReturnType<typeof vi.spyOn>;
  runNextImmediate(): void;
  runAllImmediates(): void;
} {
  const immediateCallbacks: Array<() => void> = [];
  const setImmediate = vi.spyOn(globalThis, "setImmediate").mockImplementation(
    ((callback: (...args: any[]) => void, ...args: any[]) => {
      immediateCallbacks.push(() => callback(...args));
      return 0 as any;
    }) as typeof globalThis.setImmediate,
  );
  const queueMicrotask = vi.spyOn(globalThis, "queueMicrotask").mockImplementation(
    (callback: VoidFunction) => {
      throw new Error(`unexpected queueMicrotask callback: ${String(callback)}`);
    },
  );

  return {
    setImmediate,
    queueMicrotask,
    runNextImmediate(): void {
      const callback = immediateCallbacks.shift();
      expect(callback, "expected a queued setImmediate callback").toBeDefined();
      callback!();
    },
    runAllImmediates(): void {
      while (immediateCallbacks.length !== 0) immediateCallbacks.shift()!();
    },
  };
}
