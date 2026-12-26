import { Worker } from "node:worker_threads";
import { once } from "node:events";
import { describe, expect, it, vi } from "vitest";
import { DeferredWorkerHandle } from "../src/deferred-worker-handle";
import type { ProcessGenerationEventData } from "../src/process-generation-observation";
import { MockWorkerHandle, type WorkerHandle } from "../src/worker-adapter";
import { createWorkerQuiescence, prepareProcessWorkerAbsence, sealProcessWorkerAbsence } from "../src/worker-quiescence";
import { CHILD, programRuntimeFixture } from "./support/program-runtime-fixture";

type Mode = "dead" | "stale" | "deferred" | "started" | "constructor-failure";

/** A fork or vfork through the real program runtime, on a host where ending a
 * Worker proves that it stopped (Node) or does not (browsers). */
async function mainLaunch(host: "node" | "browser", ptrWidth: 4 | 8, vfork: boolean, mode: Mode,
  factory: () => WorkerHandle = () => new MockWorkerHandle()) {
  let parentStarted = false;
  const createWorker = vi.fn(() => {
    if (mode === "constructor-failure") throw Error("factory entered and failed");
    return factory();
  });
  const h = await programRuntimeFixture({
    ptrWidth, terminationProvesQuiescence: host === "node",
    worker: () => parentStarted ? createWorker() : new MockWorkerHandle(),
  });
  parentStarted = true;
  h.runtime.observe();
  h.answers.start = mode === "constructor-failure" ? "started" : mode;
  let generation: any;
  const admit = h.runtime.observations.admit.bind(h.runtime.observations);
  h.runtime.observations.admit = (pid, info, id) => { generation = info; return admit(pid, info, id); };
  const pending = vfork ? h.vfork() : h.fork();
  void pending.catch(() => {});
  await h.startAsked;
  const mock = h.workers.at(-1)?.handle;
  if (mode === "started" && mock instanceof MockWorkerHandle) {
    mock.simulateMessage({ type: "fork_replay_ready", pid: CHILD });
  }
  return {
    pending, generation, createWorker, cancel: h.cancel, processes: h.runtime.images,
    get events(): ProcessGenerationEventData[] {
      return h.messages.flatMap((message) => message.type === "process_generation_event" ? [message.event] : []);
    },
    retire: () => h.runtime.programs.exited(CHILD, 0, "exit", generation),
    cleanup: async () => { await generation.worker.terminate(); vi.restoreAllMocks(); },
  };
}

for (const host of ["node", "browser"] as const) for (const width of [4, 8] as const) {
  describe(`${host} actual main launch (${width})`, () => {
    for (const vfork of [false, true]) {
      it(`${vfork ? "vfork" : "fork"} dead-before-start never invents a main ACK`, async () => {
        const r = await mainLaunch(host, width, vfork, "dead");
        try {
          await r.pending;
          expect(r.createWorker).not.toHaveBeenCalled();
          expect(r.events).toContainEqual(expect.objectContaining({kind: "admitted", pid: CHILD}));
          expect(r.generation.workerQuiescence.settled).toBe(false);
          expect(r.generation.workerAbsence?.proven).toBe(true);
          expect(r.events.at(-1)).toMatchObject({kind: "retired", mainFence: "missing", mainAbsent: true, leaseDisposition: "quiescent"});
          expect(r.generation.worker.start()).toBe(false); expect(r.createWorker).not.toHaveBeenCalled();
        } finally {await r.cleanup();}
      });

      it(`${vfork ? "vfork" : "fork"} attempted factory failure cannot prove absence or ACK`, async () => {
        const r = await mainLaunch(host, width, vfork, "constructor-failure");
        try {
          if (vfork) await r.pending; else await expect(r.pending).rejects.toThrow("factory entered and failed");
          expect(r.createWorker).toHaveBeenCalledOnce();
          expect(r.generation.workerQuiescence.settled).toBe(false);
          expect(r.generation.execRetirement.settled).toBe(false);
          expect(DeferredWorkerHandle.sealNeverStarted(r.generation.worker)).toBe(false);
        } finally {await r.cleanup();}
      });
    }

    it("fork stale-before-start seals exact absence, not a message ACK", async () => {
      const r = await mainLaunch(host, width, false, "stale");
      try {
        await expect(r.pending).rejects.toThrow("changed generation");
        expect(r.createWorker).not.toHaveBeenCalled();
        expect(r.generation.workerQuiescence.settled).toBe(false);
        expect(r.generation.workerAbsence?.proven).toBe(true);
        expect(r.generation.worker.start()).toBe(false); expect(r.createWorker).not.toHaveBeenCalled();
      } finally {await r.cleanup();}
    });

    for (const vfork of [false, true]) it(`${vfork ? "vfork" : "fork"} deferred cancellation seals main absence before retiring its lease`, async () => {
      const r = await mainLaunch(host, width, vfork, "deferred");
      try {
        r.cancel();
        if (vfork) await r.pending; else await expect(r.pending).rejects.toThrow("cancelled");
        expect(r.createWorker).not.toHaveBeenCalled();
        expect(r.generation.workerAbsence?.proven).toBe(true);
        expect(r.generation.workerQuiescence.settled).toBe(false);
        expect(r.generation.execRetirement.settled).toBe(false);
        expect(r.events.at(-1)).toMatchObject({kind: "retired", mainAbsent: true, mainFence: "missing", leaseDisposition: "quiescent"});
        expect(r.generation.worker.start()).toBe(false);
      } finally {await r.cleanup();}
    });

    it("attempted main without an ACK stays forced after native termination", async () => {
      const r = await mainLaunch(host, width, false, "started");
      try {
        await r.pending; await r.retire();
        expect(r.createWorker).toHaveBeenCalledOnce();
        expect(r.generation.workerAbsence?.proven).toBe(false);
        expect(r.generation.workerQuiescence.settled).toBe(false);
        expect(r.events.at(-1)).toMatchObject({kind: "retired", mainAbsent: false, mainFence: "missing", leaseDisposition: "forced"});
      } finally {await r.cleanup();}
    });

    it("an old cancelled main cannot mutate a replacement generation at the same PID", async () => {
      const r = await mainLaunch(host, width, false, "deferred");
      try {
        const replacement: any = {memory: new WebAssembly.Memory({initial: 1}), worker: new MockWorkerHandle(),
          workerQuiescence: createWorkerQuiescence(), execRetirement: createWorkerQuiescence()};
        r.processes.set(CHILD, replacement); r.cancel();
        await expect(r.pending).rejects.toThrow("cancelled");
        expect(r.processes.get(CHILD)).toBe(replacement);
        expect(replacement.workerQuiescence.settled).toBe(false);
        expect(replacement.execRetirement.settled).toBe(false);
        expect(r.generation.workerAbsence?.proven).toBe(true);
        expect(r.events.at(-1)).toMatchObject({kind: "retired", registration: "superseded", mainAbsent: true, mainFence: "missing"});
        expect(r.generation.worker.start()).toBe(false); expect(r.createWorker).not.toHaveBeenCalled();
      } finally {await r.cleanup();}
    });

    for (const vfork of [false, true]) it(`${vfork ? "vfork" : "fork"} actual main listener accepts a disposable realm's own terminal ACK`, async () => {
      let realm!: Worker;
      const r = await mainLaunch(host, width, vfork, "started", () => {
        realm = new Worker(`const {parentPort}=require('node:worker_threads');
          parentPort.on('message',()=>{});
          parentPort.once('message',()=>{parentPort.postMessage({type:'memory_quiescent',pid:${CHILD}});});
          parentPort.postMessage({type:'fork_replay_ready',pid:${CHILD}});`, {eval: true});
        return realm as unknown as WorkerHandle;
      });
      try {
        if (!vfork) await r.pending;
        expect(r.generation.workerQuiescence.settled).toBe(false);
        const exit = once(realm, "exit"); realm.postMessage("return from actual realm control");
        await r.generation.workerQuiescence.promise; await r.retire(); await exit; await r.pending;
        expect(r.createWorker).toHaveBeenCalledOnce();
        expect(r.generation.workerQuiescence.settled).toBe(true);
        expect(DeferredWorkerHandle.sealNeverStarted(r.generation.worker)).toBe(false);
        expect(r.events.at(-1)).toMatchObject({kind: "retired", mainFence: "acknowledged", mainAbsent: false, leaseDisposition: "quiescent"});
      } finally {await r.cleanup();}
    });
  });
}

it("an unknown main handle never acquires absence from terminate or a timeout", async () => {
  const handle = new MockWorkerHandle();
  const generation = {worker: handle, workerQuiescence: createWorkerQuiescence(), execRetirement: createWorkerQuiescence()};
  const absent = vi.fn(); prepareProcessWorkerAbsence(generation, absent);
  await handle.terminate();
  expect(sealProcessWorkerAbsence(generation)).toBe(false);
  expect(generation.workerQuiescence.settled).toBe(false);
  expect(generation.execRetirement.settled).toBe(false);
  expect(absent).not.toHaveBeenCalled();
});
