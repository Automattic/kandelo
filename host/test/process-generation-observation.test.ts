import { describe, expect, it, vi } from "vitest";
import { deliverProcessGenerationEvent, ProcessGenerationObservations, type ProcessGenerationEventData as ProcessGenerationEvent } from "../src/process-generation-observation";
import { ForkExternrefProcessOwner } from "../src/fork-externref-process-owner";
import { programWorkerEvents } from "../src/program-worker-events";
import { MockWorkerHandle } from "../src/worker-adapter";
import { createWorkerQuiescence, runWithProcessWorkerQuiescence } from "../src/worker-quiescence";

function setup() {
  const owner = new ForkExternrefProcessOwner();
  const generation = { memory: new WebAssembly.Memory({ initial: 1 }) };
  const token = owner.startGeneration(41);
  const events: ProcessGenerationEvent[] = [];
  const observations = new ProcessGenerationObservations(event => events.push(event));
  observations.enable();
  observations.admit(41, generation, owner.generationId(token));
  const retire = (leaseDisposition: "quiescent" | "forced", detachDisposition: "removed-or-absent" | "superseded" = "removed-or-absent") =>
    observations.retired(generation, { leaseDisposition, detachDisposition, postCommitFailed: false });
  return { owner, generation, token, observations, events, retire };
}

const retired = (events: ProcessGenerationEvent[]) => events.filter(event => event.kind === "retired");

describe("real process generation observation", () => {
  it("retains the authenticated image ID across broker replacement and same-Memory aliases", async () => {
    const r = setup();
    const replacementToken = r.owner.replaceGeneration(r.token);
    const replacement = { memory: r.generation.memory };
    r.observations.admit(41, replacement, r.owner.generationId(replacementToken));
    r.observations.mainQuiescent(r.generation);
    r.retire("quiescent", "superseded");
    expect(retired(r.events)).toEqual([{ kind: "retired", pid: 41,
      executionId: r.token.id, mainFence: "acknowledged", mainAbsent: false, threadFences: "acknowledged",
      threads: 0, acknowledgedThreads: 0, absentThreads: 0, leaseDisposition: "quiescent", registration: "superseded", postCommitFailed: false }]);
    expect(replacementToken.id).not.toBe(r.token.id);
    // A late old-worker fence cannot acknowledge the successor sharing Memory.
    r.observations.mainQuiescent(r.generation);
    r.observations.retired(replacement, { leaseDisposition: "forced", detachDisposition: "removed-or-absent", postCommitFailed: false });
    expect(retired(r.events)[1]).toMatchObject({ executionId: replacementToken.id, mainFence: "missing" });
  });

  it("semantic exit and synthetic settle do not prove the actual entry ACK", async () => {
    const r = setup();
    const synthetic = createWorkerQuiescence();
    synthetic.settle();
    r.observations.exited(r.generation, 0);
    expect(retired(r.events)).toEqual([]);
    r.retire("forced");
    expect(retired(r.events)[0]).toMatchObject({ leaseDisposition: "forced", mainFence: "missing" });
  });

  it("accepts the actual shared entry terminal message only after worker-main returns", async () => {
    const r = setup();
    let done!: () => void;
    const run = runWithProcessWorkerQuiescence({
      postMessage: message => {
        expect(message).toEqual({ type: "memory_quiescent", pid: 41 });
        r.observations.mainQuiescent(r.generation);
      }, close: () => {},
    }, { pid: 41 }, () => new Promise<void>(resolve => { done = resolve; }), () => {});
    r.observations.exited(r.generation, 0);
    expect(retired(r.events)).toHaveLength(0);
    done(); await run;
    r.retire("quiescent");
    expect(retired(r.events)[0]).toMatchObject({ mainFence: "acknowledged", leaseDisposition: "quiescent" });
  });

  it("a lost terminal post never becomes acknowledged after cleanup or timeout", async () => {
    const r = setup();
    await expect(runWithProcessWorkerQuiescence({
      postMessage: () => { throw Error("closed port"); }, close: () => {},
    }, { pid: 41 }, async () => {}, () => {})).rejects.toThrow("closed port");
    r.retire("forced");
    expect(retired(r.events)[0]).toMatchObject({ mainFence: "missing", leaseDisposition: "forced" });
  });

  it("retains the captured thread roster after removal and refuses unknown/duplicate ACKs", async () => {
    const r = setup();
    const first = {}, missing = {}, unrelated = {};
    r.observations.threadAdmitted(r.generation, first);
    r.observations.threadAdmitted(r.generation, missing);
    r.observations.threadAdmitted(r.generation, first);
    r.observations.threadQuiescent(r.generation, unrelated);
    r.observations.threadQuiescent(r.generation, first);
    r.observations.threadQuiescent(r.generation, first);
    // No dependency on a mutable threadWorkers map remaining populated.
    r.observations.mainQuiescent(r.generation);
    r.retire("forced");
    expect(retired(r.events)[0]).toMatchObject({ threads: 2, acknowledgedThreads: 1,
      mainFence: "acknowledged", threadFences: "missing", leaseDisposition: "forced" });
    r.observations.threadQuiescent(r.generation, missing);
    expect(retired(r.events)).toHaveLength(1);
  });

  it("does not use another generation's thread ACK", async () => {
    const r = setup();
    const thread = {}, other = {};
    r.observations.admit(42, other, 2);
    r.observations.threadAdmitted(r.generation, thread);
    r.observations.threadQuiescent(other, thread);
    r.retire("forced");
    expect(retired(r.events)[0]).toMatchObject({ acknowledgedThreads: 0, threadFences: "missing" });
  });

  it("has no records or emissions by default without an init subscription", () => {
    const emit = vi.fn(), observations = new ProcessGenerationObservations(emit);
    const generation = {}, thread = {};
    expect(observations.admit(41, generation, 1)).toBe(false);
    observations.mainQuiescent(generation);
    observations.threadAdmitted(generation, thread);
    observations.threadQuiescent(generation, thread);
    observations.exited(generation, 0);
    observations.retired(generation, { leaseDisposition: "forced", postCommitFailed: false, detachDisposition: "removed-or-absent" });
    expect(emit).not.toHaveBeenCalled();
    observations.enable();
    expect(observations.admit(41, generation, 1)).toBe(true);
    expect(emit).toHaveBeenCalledExactlyOnceWith({ kind: "admitted", pid: 41, executionId: 1 });
  });

  it("contains observer exceptions and freezes scalar snapshots", () => {
    const events: ProcessGenerationEvent[] = [];
    const observer = new ProcessGenerationObservations(event => {
      events.push(event); expect(Object.isFrozen(event)).toBe(true);
      expect(Object.values(event).every(value => value === null || !["object", "function"].includes(typeof value))).toBe(true);
      throw Error("observer");
    });
    observer.enable();
    const generation = {};
    expect(() => {
      observer.admit(41, generation, 1);
      observer.exited(generation, 0);
      observer.retired(generation, { leaseDisposition: "forced", detachDisposition: "removed-or-absent", postCommitFailed: false });
    }).not.toThrow();
    expect(events.map(event => event.kind)).toEqual(["admitted", "exited", "retired"]);
    observer.exited(generation, 1);
    observer.retired(generation, { leaseDisposition: "quiescent", detachDisposition: "removed-or-absent", postCommitFailed: false });
    expect(events).toHaveLength(3);
    expect(events[2]).toMatchObject({ postCommitFailed: false });
  });

  it("contains rejected async observers without delaying lifecycle completion", async () => {
    const rejected = Promise.reject(Error("async observer"));
    const delivered = deliverProcessGenerationEvent({ kind: "admitted", pid: 41, executionId: 1 }, () => rejected);
    expect(delivered).toBeUndefined();
    await Promise.resolve();
  });

  it("refuses conflicting/unknown admission without manufacturing a retirement", () => {
    const r = setup();
    expect(r.observations.admit(42, r.generation, 8)).toBe(false);
    expect(r.observations.admit(42, {}, 0)).toBe(false);
    r.observations.retired({}, { leaseDisposition: "quiescent", detachDisposition: "removed-or-absent", postCommitFailed: false });
    expect(retired(r.events)).toEqual([]);
    expect(r.events).toHaveLength(1);
  });
});

import { readFileSync } from "node:fs";

function mainListener(process: object, worker: MockWorkerHandle, observations: ProcessGenerationObservations): void {
  programWorkerEvents<any>({
    kernel: () => ({ sharedLibraries: { listen() {} } }) as never,
    current: pid => pid === 41 ? process : undefined,
    intentionallyTerminated: new WeakSet(), programs: { hasEnded: () => false, async failed() {} },
    observations, vforkPhase: () => undefined, traceVfork() {}, handleVmInterruptTimer() {},
    dispatchForkHostImport() {}, reportDiagnostic() {},
  }).listen(worker, 41);
}

it("the main listener refuses a stale worker or wrong PID", () => {
  const r = setup(), worker = new MockWorkerHandle(), wrong = new MockWorkerHandle();
  const process = { ...r.generation, worker, workerQuiescence: createWorkerQuiescence() };
  r.observations.admit(41, process, 2);
  mainListener(process, wrong, r.observations); mainListener(process, worker, r.observations);
  wrong.simulateMessage({ type: "memory_quiescent", pid: 41 });
  expect(process.workerQuiescence.settled).toBe(false);
  worker.simulateMessage({ type: "memory_quiescent", pid: 99 });
  r.observations.retired(process, { leaseDisposition: "forced", detachDisposition: "removed-or-absent", postCommitFailed: false });
  expect(retired(r.events)[0]).toMatchObject({ executionId: 2, mainFence: "missing" });
});

it("the main listener records the exact worker's terminal message", () => {
  const r = setup(), worker = new MockWorkerHandle();
  const process = { worker, workerQuiescence: createWorkerQuiescence() };
  r.observations.admit(41, process, 2);
  mainListener(process, worker, r.observations);
  worker.simulateMessage({ type: "memory_quiescent", pid: 41 });
  expect(process.workerQuiescence.settled).toBe(true);
  r.observations.retired(process, { leaseDisposition: "quiescent", detachDisposition: "removed-or-absent", postCommitFailed: false });
  expect(retired(r.events)[0]).toMatchObject({ executionId: 2, mainFence: "acknowledged" });
});

it.each(["node", "browser"])("the %s host subscribes only for an embedder that listens", (peer) => {
  const host = readFileSync(new URL(`../src/${peer}-kernel-host.ts`, import.meta.url), "utf8");
  expect(host).toContain('observeProcessGenerations: typeof this.options.onProcessGenerationEvent === "function"');
});

it("records sealed absence separately, without counting unknown, duplicate or late ACKs", async () => {
  const r = setup(), absent = {}, acknowledged = {}, unknown = {};
  r.observations.threadAdmitted(r.generation, absent);
  r.observations.threadAdmitted(r.generation, acknowledged);
  r.observations.threadAbsent({}, absent);
  r.observations.threadAbsent(r.generation, unknown);
  r.observations.threadAbsent(r.generation, absent);
  r.observations.threadAbsent(r.generation, absent);
  r.observations.threadQuiescent(r.generation, absent);
  r.observations.threadQuiescent(r.generation, acknowledged);
  r.observations.threadAbsent(r.generation, acknowledged);
  r.observations.mainQuiescent(r.generation);
  r.retire("quiescent");
  expect(retired(r.events)[0]).toMatchObject({ threads: 2, acknowledgedThreads: 1, absentThreads: 1,
    mainFence: "acknowledged", threadFences: "acknowledged-or-absent", leaseDisposition: "quiescent" });
  r.observations.threadAbsent(r.generation, unknown);
  expect(retired(r.events)).toHaveLength(1);
});

it("separate main absence cannot manufacture an acknowledged fence or affect a replacement", async () => {
  const r = setup(); const replacement = {};
  r.observations.admit(41, replacement, 999);
  r.observations.mainAbsent(r.generation);
  r.observations.mainAbsent(r.generation);
  r.retire("quiescent");
  expect(retired(r.events)[0]).toMatchObject({mainFence: "missing", mainAbsent: true, leaseDisposition: "quiescent"});
  r.observations.mainAbsent(r.generation); // retired identity remains a tombstone
  r.observations.retired(replacement, {leaseDisposition: "forced", postCommitFailed: false, detachDisposition: "removed-or-absent"});
  expect(retired(r.events)[1]).toMatchObject({executionId: 999, mainFence: "missing", mainAbsent: false});
});
