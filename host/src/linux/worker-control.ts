// SPDX-License-Identifier: GPL-2.0-or-later

type Usage = { instances: number; configuredBytes: number };

type WorkerRequest =
  | { type: "get-memory"; id: number }
  | { type: "close" };

type WorkerResponse =
  | { type: "ready" }
  | { type: "memory"; id: number; usage: Usage }
  | { type: "closed" }
  | { type: "failed"; message: string };

interface ControlPort {
  close(): void;
  start(): void;
  postMessage(value: WorkerRequest | WorkerResponse): void;
  listen(listener: (message: WorkerRequest | WorkerResponse) => void, failure: (error: Error) => void): void;
}

interface Runtime {
  close(): Promise<void>;
  memoryUsage(): Usage | Promise<Usage>;
}

export interface LinuxRuntimeControl {
  ready: Promise<void>;
  memoryUsage(): Promise<Usage>;
  close(): Promise<void>;
  workerFailed(error: Error): void;
}

const OPERATION_TIMEOUT_MS = 15_000;
const MAX_PENDING_READS = 16;

export function serveControl(port: ControlPort, startup: () => Promise<Runtime>): void {
  const service = startup();
  let closing: Promise<void> | undefined;
  const fail = (error: unknown) => {
    port.postMessage({ type: "failed", message: error instanceof Error ? error.message : String(error) });
    port.close();
  };
  function close() {
    return closing ??= service.then(runtime => runtime.close());
  }
  port.listen(message => {
    if (message.type === "close") {
      void close().then(() => {
        port.postMessage({ type: "closed" });
        port.close();
      }, fail);
    } else if (message.type === "get-memory" && closing === undefined) {
      void service.then(async runtime => port.postMessage({
        type: "memory", id: message.id, usage: await runtime.memoryUsage(),
      })).catch(fail);
    }
  }, () => { void close().catch(fail); });
  port.start();
  void service.then(() => {
    if (!closing) port.postMessage({ type: "ready" });
  }, fail);
}

export function ownControl(port: ControlPort, terminate: () => void | Promise<void>): LinuxRuntimeControl {
  const ready = Promise.withResolvers<void>();
  const stopped = Promise.withResolvers<void>();
  const pending = new Map<number, PromiseWithResolvers<Usage>>();
  let closing: Promise<void> | undefined;
  let retirement: Promise<void> | undefined;
  let ended = false;
  let next = 1;
  const stopWorker = () => retirement ??= Promise.resolve().then(() => {
    port.close();
    return terminate();
  });
  function workerFailed(error: Error) {
    if (ended) return;
    ended = true;
    ready.reject(error);
    if (closing) stopped.reject(error);
    for (const read of pending.values()) read.reject(error);
    pending.clear();
    void stopWorker().catch(() => {});
  }
  port.listen(message => {
    if (ended) return;
    if (message.type === "ready") ready.resolve();
    if (message.type === "memory") {
      pending.get(message.id)?.resolve(message.usage);
      pending.delete(message.id);
    }
    if (message.type === "closed" && closing) {
      ended = true;
      stopped.resolve();
    }
    if (message.type === "failed") workerFailed(new Error(message.message));
  }, workerFailed);
  port.start();
  const startupTimer = setTimeout(() => workerFailed(new Error("The Linux worker did not start")), OPERATION_TIMEOUT_MS);
  void ready.promise.finally(() => clearTimeout(startupTimer)).catch(() => {});

  function memoryUsage(): Promise<Usage> {
    if (closing || ended) return Promise.reject(new Error("The Linux worker has stopped"));
    if (pending.size >= MAX_PENDING_READS) return Promise.reject(new Error("Too many pending Linux memory queries"));
    const id = next++;
    const read = Promise.withResolvers<Usage>();
    pending.set(id, read);
    const timer = setTimeout(() => {
      pending.delete(id);
      read.reject(new Error("The Linux memory query timed out"));
    }, OPERATION_TIMEOUT_MS);
    try { port.postMessage({ type: "get-memory", id }); }
    catch (error) { read.reject(error); pending.delete(id); }
    return read.promise.finally(() => clearTimeout(timer));
  }

  function close(): Promise<void> {
    if (closing) return closing;
    if (ended) return stopWorker();
    closing = Promise.resolve().then(async () => {
      const timer = setTimeout(() => stopped.reject(new Error("Linux instance teardown was not confirmed")), OPERATION_TIMEOUT_MS);
      const error = new Error("The Linux worker is closing");
      ready.reject(error);
      for (const read of pending.values()) read.reject(error);
      pending.clear();
      try {
        port.postMessage({ type: "close" });
        await stopped.promise;
      } finally {
        clearTimeout(timer);
        ended = true;
        await stopWorker();
      }
    });
    return closing;
  }

  return { ready: ready.promise, memoryUsage, close, workerFailed };
}

export function controls(port: MessagePort): ControlPort {
  return {
    close: () => port.close(),
    start: () => port.start(),
    postMessage: value => port.postMessage(value),
    listen(listener, failure) {
      port.onmessage = ({ data }) => listener(data);
      port.onmessageerror = () => failure(new Error("The Linux worker sent an unreadable response"));
      port.addEventListener("close", () => failure(new Error("The Linux worker control port closed")));
    },
  };
}
