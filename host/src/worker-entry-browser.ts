import { receiveGroupedWorkerInitialization } from "./grouped-worker-initialization";
import { centralizedWorkerMain, centralizedThreadWorkerMain } from "./worker-main";
import {
  isDirectPrepareMessage,
  isSpareWorkerRetireMessage,
  SPARE_WORKER_RETIRED,
  type CentralizedWorkerInitMessage,
  type CentralizedThreadInitMessage,
} from "./worker-protocol";
import { runWithProcessWorkerQuiescence } from "./worker-quiescence";
import { isJavaScriptCoreUserAgent } from "./runtime-memory-profile";
import { drainRetainedInstances, retainWasmInstancesUntilWorkerEnds } from "./wasm-instance-retention";
import { prepareDirectKernel, preparedKernelMemory, releasePreparedDirectKernel } from "./direct/direct-kernel-instance";
import { holdWorkerLifeLock } from "./worker-life-lock";
import {
  isBrowserSupervisorInit, isKernelPortMessage, type KernelToSupervisorMessage, type LifeLockHeldMessage,
} from "./worker-supervisor-protocol";
import { readKernelPort } from "./kernel-port-reader";
import { runWorkerSupervisor } from "./worker-supervisor";
import { BrowserWorkerAdapter } from "./worker-adapter-browser";
import { workerEventLoopTurns } from "./worker-event-loop-turns";
import { trackRealmIdle, type TimerScope } from "./browser-realm-idle";

// Web Worker global scope
const sw = globalThis as unknown as {
  onmessage: ((e: MessageEvent) => void) | null;
  postMessage(msg: unknown, transfer?: Transferable[]): void;
  close(): void;
};

// [RUNTIME-WORKAROUND: WEBKIT-WORKER-OVERDUE-TIMER-STALL] A spare Worker
// and the Worker supervisor sit idle between launches, and a launch takes
// each of them more than one message.
workerEventLoopTurns();

// [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
// JavaScriptCore crashes when a sibling grows process memory while an
// instance importing it is destroyed. There, instances live until the
// Worker's drain has seen each one collected, after its fence; only then
// may the Worker end (wasm-instance-retention.ts). The Worker supervisor
// makes the same decision from the same user agent.
const drainBeforeEnding = isJavaScriptCoreUserAgent(navigator.userAgent);
if (drainBeforeEnding) retainWasmInstancesUntilWorkerEnds();

// Where the engine frees a finished process's instances without a drain, the
// realm can run another process (docs/architecture.md, "Worker adapters").
// WHY not on JavaScriptCore: its Worker keeps every instance, and the process
// memory each one holds, until the drain that ends the Worker.
const realmIsIdle = drainBeforeEnding ? undefined : trackRealmIdle(globalThis as unknown as TimerScope);

// Process exit is cooperative through the existing syscall channel: the kernel
// completes the exit syscall, worker-main returns, and this entry publishes an
// exact memory-quiescence fence. There is no separate shutdown postMessage
// handler because a running guest can remain parked inside Wasm Atomics.wait.
const receive = (e: MessageEvent): void => {
  // A spare's first message may be its direct-kernel preparation; the init
  // follows.
  if (isDirectPrepareMessage(e.data)) {
    prepareDirectKernel(e.data.preparation);
    return;
  }
  sw.onmessage = null;
  // The adapter ends a spare no launch took (worker-adapter-browser.ts).
  // Answering from here proves this entry finished loading.
  if (isSpareWorkerRetireMessage(e.data)) {
    // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] A
    // spare's prepared kernel instance is registered on the kernel memory,
    // which another Worker may grow: collect it before this Worker ends.
    void (async () => {
      if (drainBeforeEnding) {
        const memory = preparedKernelMemory();
        releasePreparedDirectKernel();
        await drainRetainedInstances(memory === undefined ? [] : [memory]);
      }
      sw.postMessage(SPARE_WORKER_RETIRED);
      sw.close();
    })();
    return;
  }
  // The page starts the Worker supervisor from this entry too, so it needs
  // no bundle of its own (host/src/worker-supervisor.ts).
  if (isBrowserSupervisorInit(e.data)) {
    const kernelPort = e.data.port;
    workerEventLoopTurns().noteMessagesFrom(kernelPort);
    runWorkerSupervisor({
      postMessage: (message, transfer) => kernelPort.postMessage(message, transfer ?? []),
      onMessage: (handler) => {
        kernelPort.onmessage = (event: MessageEvent) => handler(event.data as KernelToSupervisorMessage);
      },
    }, new BrowserWorkerAdapter(e.data.workerEntryUrl), {
      locks: navigator.locks,
      // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
      terminateAfterFence: drainBeforeEnding,
    });
    return;
  }
  // Held before the activation can attach an in-thread kernel instance and
  // until it returns; the Worker supervisor watches it (worker-life-lock.ts).
  const holdLifeLock = (lifeLock: string | undefined) => holdWorkerLifeLock(lifeLock,
    () => sw.postMessage({ type: "kandelo_life_lock_held" } satisfies LifeLockHeldMessage));
  // Started by the Worker supervisor: the kernel's messages come on this
  // Worker's own channel from the kernel Worker, not from the parent.
  const fromKernel = isKernelPortMessage(e.data)
    ? readKernelPort((deliver) => {
      const port = (e.data as { port: MessagePort }).port;
      workerEventLoopTurns().noteMessagesFrom(port);
      port.onmessage = (event: MessageEvent) => deliver(event.data);
      return () => { port.onmessage = null; port.close(); };
    })
    : undefined;
  const nextMessage = fromKernel
    ? () => fromKernel.next()
    : () => new Promise<unknown>(resolve => { sw.onmessage = event => { sw.onmessage = null; resolve(event.data); }; });
  void (fromKernel ? fromKernel.next() : Promise.resolve(e.data)).then(first =>
    receiveGroupedWorkerInitialization(first, nextMessage, message => sw.postMessage(message)),
  ).finally(() => fromKernel?.close()).then(async ({ init: initData, grouped, stopped }) => {
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] Before
  // the fence that lets the kernel end this Worker, collect every instance
  // on a shared memory while their Memory objects are still alive.
  // The memories are read when the drain runs: an attach records the kernel
  // memory after the activation starts.
  const drainFor = (memories: () => (WebAssembly.Memory | undefined)[]) => drainBeforeEnding
    ? () => {
      releasePreparedDirectKernel();
      return drainRetainedInstances(memories().filter((m): m is WebAssembly.Memory => m !== undefined),
        (waitedMs, remaining) => console.warn(
          `[worker-entry-browser] ${remaining} Wasm instance(s) still reachable after ${Math.round(waitedMs / 1000)} s; this Worker cannot end until they are released`));
    }
    : undefined;
  // WHY: a grouped-memory realm stays attached to its group.
  const reusable = grouped ? undefined : realmIsIdle;
  let reuse = false;
  if (stopped) {
    // A spare's prepared kernel instance is still registered here.
    await runWithProcessWorkerQuiescence(sw, { pid: stopped.pid,
      ...(stopped.tid === stopped.pid ? {} : { tid: stopped.tid }), memoryGroup: stopped }, async () => {}, () => {},
      undefined, drainFor(() => [preparedKernelMemory()]));
    return;
  }
  const data = initData as { type: string };

  const port = {
    postMessage: (msg: unknown, transfer?: unknown[]) =>
      sw.postMessage(msg, transfer as Transferable[]),
    on: (event: string, handler: (...args: unknown[]) => void) => {
      if (event === "message") {
        sw.onmessage = (ev: MessageEvent) => handler(ev.data);
      }
    },
    close: () => sw.close(),
  };
  if (data.type === "centralized_init") {
    const init = initData as CentralizedWorkerInitMessage;
    reuse = await runWithProcessWorkerQuiescence(
      port,
      { pid: init.pid, ...(grouped ? { memoryGroup: grouped.descriptor.receipt } : {}) },
      async () => {
        const releaseLifeLock = await holdLifeLock(init.direct?.lifeLock);
        try { await centralizedWorkerMain(port, init, grouped); } finally { releaseLifeLock(); grouped?.detach(); }
      },
      (error) =>
        console.error(
          `[worker-entry-browser] worker main error pid=${init.pid}`,
          error instanceof Error ? `${error.message}\n${error.stack}` : String(error),
        ),
      reusable,
      drainFor(() => [init.memory, init.direct?.memory, preparedKernelMemory()]),
    );
  } else if (data.type === "centralized_thread_init") {
    const init = initData as CentralizedThreadInitMessage;
    reuse = await runWithProcessWorkerQuiescence(
      port,
      { pid: init.pid, tid: init.tid, ...(grouped ? { memoryGroup: grouped.descriptor.receipt } : {}) },
      async () => {
        const releaseLifeLock = await holdLifeLock(init.direct?.lifeLock);
        try { await centralizedThreadWorkerMain(port, init, grouped); } finally { releaseLifeLock(); grouped?.detach(); }
      },
      (error) =>
        console.error(
          `[worker-entry-browser] thread worker main error`
            + ` pid=${init.pid} tid=${init.tid}`,
          error instanceof Error ? `${error.message}\n${error.stack}` : String(error),
        ),
      reusable,
      drainFor(() => [init.memory, init.direct?.memory, preparedKernelMemory()]),
    );
  } else {
    throw new Error(`Unknown worker init type: ${data.type}`);
  }
  if (reuse) {
    // The idle realm waits for the adapter's next init message, with a kernel
    // instance prepared again if it had one. The adapter may have posted that
    // message already: it is delivered once this task ends.
    sw.onmessage = receive;
    prepareDirectKernel();
  }
  }).catch(error => {
    // Surface failed initialization through the normal Worker error route.
    // No task identity or quiescence fence exists at this point.
    setTimeout(() => { throw error; }, 0);
  });
};
sw.onmessage = receive;
