import { afterEach, describe, expect, it, vi } from "vitest";
import {
  beginProcessWorkerExecution,
  cancelProcessWorkerStartup,
  createProcessWorkerStartupPermit,
  createWorkerQuiescence,
  isProcessWorkerStartupCanceled,
  createThreadWorkerReadiness,
  eitherWorkerQuiescence,
  runWithProcessWorkerQuiescence,
} from "../src/worker-quiescence";

afterEach(() => {
  vi.useRealTimers();
});

describe("exec replacement startup permit", () => {
  it("blocks entry after the kernel host cancels startup", () => {
    const permit = createProcessWorkerStartupPermit();
    const workerPermit = structuredClone(permit);
    expect(cancelProcessWorkerStartup(permit)).toBe(true);
    expect(isProcessWorkerStartupCanceled(workerPermit)).toBe(true);
    expect(beginProcessWorkerExecution(workerPermit)).toBe(false);
  });

  it("leaves an executing Worker on the ordinary retirement path", () => {
    const permit = createProcessWorkerStartupPermit();
    expect(beginProcessWorkerExecution(structuredClone(permit))).toBe(true);
    expect(cancelProcessWorkerStartup(permit)).toBe(false);
    expect(isProcessWorkerStartupCanceled(permit)).toBe(false);
  });
});

describe("exact process Worker quiescence fences", () => {
  it("publishes the exact terminal identity before closing the realm", async () => {
    const events: unknown[] = [];
    await runWithProcessWorkerQuiescence(
      {
        postMessage: (message) => events.push(message),
        close: () => events.push("close"),
      },
      { pid: 41, tid: 43 },
      async () => {
        events.push("worker-main returned");
      },
      (error) => events.push(error),
    );

    expect(events).toEqual([
      "worker-main returned",
      { type: "memory_quiescent", pid: 41, tid: 43 },
      "close",
    ]);
  });

  it("still fences and closes after worker-main rejects", async () => {
    const events: unknown[] = [];
    const failure = new Error("trap");
    await runWithProcessWorkerQuiescence(
      {
        postMessage: (message) => events.push(message),
        close: () => events.push("close"),
      },
      { pid: 41 },
      async () => {
        throw failure;
      },
      (error) => events.push(error),
    );

    expect(events).toEqual([
      failure,
      { type: "memory_quiescent", pid: 41 },
      "close",
    ]);
  });

  it("settles one terminal ownership fence idempotently", async () => {
    const quiescence = createWorkerQuiescence();
    expect(quiescence.settled).toBe(false);

    quiescence.settle();
    quiescence.settle();

    await quiescence.promise;
    expect(quiescence.settled).toBe(true);
  });

  it("settles an either fence at once when one side already has", () => {
    const settled = createWorkerQuiescence();
    settled.settle();
    expect(eitherWorkerQuiescence(createWorkerQuiescence(), settled).settled).toBe(true);
    expect(eitherWorkerQuiescence(createWorkerQuiescence(), createWorkerQuiescence()).settled).toBe(false);
  });
});

describe("thread Worker startup acknowledgement", () => {
  it("keeps clone pending until its exact initialization acknowledgement", async () => {
    const startup = createThreadWorkerReadiness();
    let outcome: boolean | undefined;
    startup.promise.then(value => { outcome = value; });
    await Promise.resolve();
    expect(outcome).toBeUndefined();
    startup.ready();
    await expect(startup.promise).resolves.toBe(true);
    startup.retire();
    await expect(startup.promise).resolves.toBe(true);
  });
  it("releases failed or cancelled startup without accepting a late acknowledgement", async () => {
    const startup = createThreadWorkerReadiness();
    startup.retire();
    startup.ready();
    await expect(startup.promise).resolves.toBe(false);
  });
});

describe("runWithProcessWorkerQuiescence drain", () => {
  // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] The
  // fence goes before the drain, so the kernel reaps the process without
  // waiting for the collector; the drain message and close follow it.
  const terminalPort = () => {
    const events: unknown[] = [];
    return { events, port: { postMessage: (message: unknown) => { events.push(message); }, close: () => { events.push("close"); } } };
  };

  it("posts the fence, then drains, then says so and closes", async () => {
    const { events, port } = terminalPort();
    let endDrain!: () => void;
    const done = runWithProcessWorkerQuiescence(port, { pid: 4 }, async () => {}, () => {},
      () => new Promise<void>((resolve) => { events.push("drain"); endDrain = resolve; }));
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    expect(events).toEqual([{ type: "memory_quiescent", pid: 4 }, "drain"]);
    endDrain();
    await done;
    expect(events).toEqual([
      { type: "memory_quiescent", pid: 4 }, "drain", { type: "kandelo_instances_drained" }, "close",
    ]);
  });

  it("still says it drained when the drain fails", async () => {
    const { events, port } = terminalPort();
    const errors: unknown[] = [];
    await runWithProcessWorkerQuiescence(port, { pid: 4 }, async () => {}, (error) => { errors.push(error); },
      () => Promise.reject(new Error("drain failed")));
    expect(errors).toHaveLength(1);
    expect(events.slice(1)).toEqual([{ type: "kandelo_instances_drained" }, "close"]);
  });
});
