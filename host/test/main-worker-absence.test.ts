import { Worker } from "node:worker_threads";
import { once } from "node:events";
import { describe, expect, it, vi } from "vitest";
import { DeferredWorkerHandle } from "../src/deferred-worker-handle";
import type { ProcessGenerationEventData } from "../src/process-generation-observation";
import { MockWorkerHandle, type WorkerHandle } from "../src/worker-adapter";
import { createWorkerQuiescence, prepareProcessWorkerAbsence, sealProcessWorkerAbsence } from "../src/worker-quiescence";
import { CHILD, programRuntimeFixture } from "./support/program-runtime-fixture";

type Mode = "dead" | "stale" | "started" | "constructor-failure";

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
  h.answers.start = mode === "constructor-failure" || mode === "started" ? "running" : mode === "dead" ? 137 : mode;
  let generation: any;
  const admit = h.runtime.observations.admit.bind(h.runtime.observations);
  h.runtime.observations.admit = (pid, info, id) => { generation = info; return admit(pid, info, id); };
  const pending = vfork ? h.vfork() : h.fork();
  await h.startAsked;
  const mock = h.workers.at(-1)?.handle;
  if (mode === "started" && mock instanceof MockWorkerHandle) {
    mock.simulateMessage({ type: "fork_replay_ready", pid: CHILD });
  }
  return {
    pending, generation, createWorker, processes: h.runtime.images,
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

      it(`${vfork ? "vfork" : "fork"} knows that a Worker which the engine refused is absent, without an ACK`, async () => {
        const r = await mainLaunch(host, width, vfork, "constructor-failure");
        try {
          expect(await r.pending).toBe(vfork ? "contained" : 11);
          expect(r.createWorker).toHaveBeenCalledOnce();
          expect(r.generation.workerQuiescence.settled).toBe(false);
          expect(r.generation.execRetirement.settled).toBe(false);
          expect(DeferredWorkerHandle.sealNeverStarted(r.generation.worker)).toBe(true);
        } finally {await r.cleanup();}
      });
    }

    it("fork stale-before-start seals exact absence, not a message ACK", async () => {
      const r = await mainLaunch(host, width, false, "stale");
      try {
        expect(await r.pending).toBe(12);
        expect(r.createWorker).not.toHaveBeenCalled();
        expect(r.generation.workerQuiescence.settled).toBe(false);
        expect(r.generation.workerAbsence?.proven).toBe(true);
        expect(r.generation.worker.start()).toBe(false); expect(r.createWorker).not.toHaveBeenCalled();
      } finally {await r.cleanup();}
    });

    it("attempted main without an ACK is gone only once its thread is joined", async () => {
      const r = await mainLaunch(host, width, false, "started");
      try {
        await r.pending; await r.retire();
        expect(r.createWorker).toHaveBeenCalledOnce();
        expect(r.generation.workerAbsence?.proven).toBe(false);
        expect(r.generation.workerQuiescence.settled).toBe(false);
        expect(r.events.at(-1)).toMatchObject({kind: "retired", mainAbsent: false, mainFence: "missing",
          // Only Node says that the thread has ended.
          leaseDisposition: host === "node" ? "quiescent" : "forced"});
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
