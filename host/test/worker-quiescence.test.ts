import { afterEach, describe, expect, it, vi } from "vitest";
import { createWorkerAbsence, DeferredWorkerHandle } from "../src/deferred-worker-handle";
import { MockWorkerAdapter } from "../src/worker-adapter";

import {
  beginProcessWorkerExecution,
  cancelProcessWorkerStartup,
  createProcessWorkerStartupPermit,
  createWorkerQuiescence,
  isProcessWorkerStartupCanceled,
  prepareProcessWorkerAbsence,
  processWorkerRetirementProven,
  createThreadWorkerReadiness,
  eitherWorkerQuiescence,
  retireWorkerBatch,
  runWithProcessWorkerQuiescence,
  waitForExecRetirement,
  waitForProcessWorkerRetirement,
  waitForWorkerQuiescence,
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
  it("skips a fence wait when the factory threw before attaching listeners", async () => {
    vi.useFakeTimers();
    const generation = {
      worker: new DeferredWorkerHandle(() => { throw new Error("factory failed"); }),
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
    };
    const reportAbsent = vi.fn();
    prepareProcessWorkerAbsence(generation, reportAbsent);
    expect(() => generation.worker.start()).toThrow("factory failed");

    const retirement = waitForProcessWorkerRetirement(generation, 5_000, true);
    expect(vi.getTimerCount()).toBe(0);
    await expect(retirement).resolves.toBe(false);
    expect(generation.workerQuiescence.settled).toBe(false);
    expect(generation.execRetirement.settled).toBe(false);
    expect(reportAbsent).not.toHaveBeenCalled();
    expect(processWorkerRetirementProven(generation)).toBe(false);
  });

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

  it("keeps an idle realm's port open and says it can be reused", async () => {
    const events: unknown[] = [];
    const reused = await runWithProcessWorkerQuiescence(
      {
        postMessage: (message) => events.push(message),
        close: () => events.push("close"),
      },
      { pid: 41 },
      async () => {
        events.push("worker-main returned");
      },
      (error) => events.push(error),
      () => true,
    );

    expect(reused).toBe(true);
    expect(events).toEqual([
      "worker-main returned",
      { type: "memory_quiescent", pid: 41, reusable: true },
    ]);
  });

  it("closes a realm that is busy, failed, or could not post its fence", async () => {
    const run = async (options: {
      reusable: () => boolean;
      fail?: boolean;
      postFails?: boolean;
    }) => {
      const events: unknown[] = [];
      const reused = await runWithProcessWorkerQuiescence(
        {
          postMessage: (message) => {
            if (options.postFails) throw new Error("closed port");
            events.push(message);
          },
          close: () => events.push("close"),
        },
        { pid: 41 },
        async () => {
          if (options.fail) throw new Error("trap");
        },
        () => {},
        options.reusable,
      ).catch(() => "rejected" as const);
      return { reused, events };
    };

    await expect(run({ reusable: () => false })).resolves.toEqual({
      reused: false,
      events: [{ type: "memory_quiescent", pid: 41 }, "close"],
    });
    await expect(run({ reusable: () => { throw new Error("probe"); } })).resolves.toEqual({
      reused: false,
      events: [{ type: "memory_quiescent", pid: 41 }, "close"],
    });
    const asked = vi.fn(() => true);
    await expect(run({ reusable: asked, fail: true })).resolves.toEqual({
      reused: false,
      events: [{ type: "memory_quiescent", pid: 41 }, "close"],
    });
    expect(asked).not.toHaveBeenCalled();
    await expect(run({ reusable: () => true, postFails: true })).resolves.toEqual({
      reused: "rejected",
      events: ["close"],
    });
  });

  it("settles one terminal ownership fence idempotently", async () => {
    const quiescence = createWorkerQuiescence();
    expect(quiescence.settled).toBe(false);

    const waiting = waitForWorkerQuiescence(quiescence, 1_000);
    quiescence.settle();
    quiescence.settle();

    await expect(waiting).resolves.toBe(true);
    expect(quiescence.settled).toBe(true);
  });

  it("bounds a missing terminal message without treating timeout as proof", async () => {
    vi.useFakeTimers();
    const quiescence = createWorkerQuiescence();
    const waiting = waitForWorkerQuiescence(quiescence, 25);

    await vi.advanceTimersByTimeAsync(25);

    await expect(waiting).resolves.toBe(false);
    expect(quiescence.settled).toBe(false);
  });

  it("requires both exec retirement and final memory quiescence", async () => {
    vi.useFakeTimers();
    const retirement = createWorkerQuiescence();
    const quiescence = createWorkerQuiescence();
    const incomplete = waitForExecRetirement(
      retirement,
      quiescence,
      25,
    );
    retirement.settle();

    await vi.advanceTimersByTimeAsync(25);
    await expect(incomplete).resolves.toBe(false);

    const complete = waitForExecRetirement(
      retirement,
      quiescence,
      25,
    );
    quiescence.settle();
    await expect(complete).resolves.toBe(true);
  });

  it("accepts a thread's own exit in place of exec retirement", async () => {
    vi.useFakeTimers();
    const generation = {
      worker: new DeferredWorkerHandle(() => { throw new Error("not started"); }),
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
      threadExit: createWorkerQuiescence(),
    };
    const waiting = waitForProcessWorkerRetirement(generation, 5_000, true);
    generation.threadExit.settle();
    generation.workerQuiescence.settle();

    await vi.advanceTimersByTimeAsync(0);
    await expect(waiting).resolves.toBe(true);
    expect(generation.execRetirement.settled).toBe(false);
  });

  it("still waits for exec retirement from a Worker that has no thread exit", async () => {
    vi.useFakeTimers();
    const generation = {
      worker: new DeferredWorkerHandle(() => { throw new Error("not started"); }),
      workerQuiescence: createWorkerQuiescence(),
      execRetirement: createWorkerQuiescence(),
    };
    const waiting = waitForProcessWorkerRetirement(generation, 5_000, true);
    generation.workerQuiescence.settle();

    await vi.advanceTimersByTimeAsync(5_000);
    await expect(waiting).resolves.toBe(false);
  });

  it("settles an either fence at once when one side already has", () => {
    const settled = createWorkerQuiescence();
    settled.settle();
    expect(eitherWorkerQuiescence(createWorkerQuiescence(), settled).settled).toBe(true);
    expect(eitherWorkerQuiescence(createWorkerQuiescence(), createWorkerQuiescence()).settled).toBe(false);
  });
});

describe("terminal worker batch retirement", () => {
  const workers = (count: number) => Array.from({ length: count }, () => ({
    fence: createWorkerQuiescence(),
    stopped: false,
    released: false,
  }));

  it("overlaps eleven acknowledged settle intervals without releasing metadata early", async () => {
    vi.useFakeTimers();
    const batch = workers(11);
    for (const worker of batch) worker.fence.settle();
    const terminate = vi.fn(async (worker: typeof batch[number]) => {
      await new Promise((resolve) => setTimeout(resolve, 250));
      worker.stopped = true;
    });
    const retirement = retireWorkerBatch({
      workers: batch,
      mayRetireTogether: true,
      retirementProven: (worker) => worker.fence.settled,
      terminate,
      release: (worker) => {
        expect(worker.stopped).toBe(true);
        worker.released = true;
      },
    });
    expect(terminate).toHaveBeenCalledTimes(11);
    await vi.advanceTimersByTimeAsync(249);
    expect(batch.some((worker) => worker.released)).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    await expect(retirement).resolves.toBe(true);
    expect(batch.every((worker) => worker.released)).toBe(true);
  });

  it.each(["thread", "main"])("keeps containment serial without the %s fence", async (missing) => {
    vi.useFakeTimers();
    const batch = workers(2);
    if (missing === "main") for (const worker of batch) worker.fence.settle();
    const terminate = vi.fn(async () => {
      await new Promise((resolve) => setTimeout(resolve, 250));
    });
    const retirement = retireWorkerBatch({
      workers: batch,
      mayRetireTogether: missing !== "main",
      retirementProven: (worker) => worker.fence.settled,
      terminate,
      release: () => {},
    });
    expect(terminate).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(250);
    expect(terminate).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(250);
    await expect(retirement).resolves.toBe(missing === "main");
  });

  it("accepts a late real acknowledgement and never manufactures one", async () => {
    const batch = workers(2);
    const retirement = retireWorkerBatch({
      workers: batch,
      mayRetireTogether: false,
      retirementProven: (worker) => worker.fence.settled,
      terminate: async (worker) => { worker.fence.settle(); },
      release: () => {},
    });
    await expect(retirement).resolves.toBe(true);
  });

  it("waits for remaining retirements after an independent termination fails", async () => {
    const batch = workers(2);
    for (const worker of batch) worker.fence.settle();
    let finish!: () => void;
    const blocked = new Promise<void>((resolve) => { finish = resolve; });
    const failure = new Error("worker did not terminate");
    const released: unknown[] = [];
    const retirement = retireWorkerBatch({
      workers: batch,
      mayRetireTogether: true,
      retirementProven: (worker) => worker.fence.settled,
      terminate: (worker) => worker === batch[0] ? Promise.reject(failure) : blocked,
      release: (worker) => { released.push(worker); },
    });
    const rejected = expect(retirement).rejects.toBe(failure);
    await Promise.resolve();
    expect(released).toEqual([]);
    finish();
    await rejected;
    expect(released).toEqual([batch[1]]);
  });
});


it("batches sealed absence with an ACK without manufacturing either fence", async () => {
  const never = new DeferredWorkerHandle(() => { throw Error("must not construct"); });
  const absent = createWorkerAbsence(never, () => {});
  const ack = createWorkerQuiescence(), none = createWorkerQuiescence();
  ack.settle(); expect(absent.seal()).toBe(true);
  const batch = [{ fence: ack, absent: false }, { fence: none, absent: absent.proven }];
  const terminate = vi.fn(async () => {});
  await expect(retireWorkerBatch({ workers: batch, mayRetireTogether: true,
    retirementProven: worker => worker.absent || worker.fence.settled,
    terminate, release: () => {},
  })).resolves.toBe(true);
  expect(terminate).toHaveBeenCalledTimes(2);
  expect(none.settled).toBe(false);
  expect(never.start()).toBe(false);
});

it.each(["attempted", "started", "unknown"] as const)(
  "a %s realm without an ACK keeps serial containment and missing proof", async mode => {
    const backing = new MockWorkerAdapter().createWorker({});
    const handle = mode === "unknown" ? backing : new DeferredWorkerHandle(() => {
      if (mode === "attempted") throw Error("unknown construction outcome");
      return backing;
    });
    if (handle instanceof DeferredWorkerHandle) {
      if (mode === "attempted") expect(() => handle.start()).toThrow("unknown construction");
      else handle.start();
    }
    await handle.terminate();
    const absent = createWorkerAbsence(handle, () => { throw Error("false absence"); });
    expect(absent.seal()).toBe(false);
    const fence = createWorkerQuiescence();
    let unblock!: () => void;
    const blocked = new Promise<void>(resolve => { unblock = resolve; });
    const stop = vi.fn(async (index: number) => { if (index === 0) await blocked; });
    const result = retireWorkerBatch({ workers: [0, 1], mayRetireTogether: true,
      retirementProven: () => absent.proven || fence.settled,
      terminate: stop, release: () => {},
    });
    expect(stop).toHaveBeenCalledExactlyOnceWith(0);
    unblock(); await expect(result).resolves.toBe(false);
    expect(stop).toHaveBeenCalledTimes(2);
    expect(fence.settled).toBe(false);
  },
);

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
    const done = runWithProcessWorkerQuiescence(port, { pid: 4 }, async () => {}, () => {}, undefined,
      () => new Promise<void>((resolve) => { events.push("drain"); endDrain = resolve; }));
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    expect(events).toEqual([{ type: "memory_quiescent", pid: 4 }, "drain"]);
    endDrain();
    await expect(done).resolves.toBe(false);
    expect(events).toEqual([
      { type: "memory_quiescent", pid: 4 }, "drain", { type: "kandelo_instances_drained" }, "close",
    ]);
  });

  it("still says it drained when the drain fails", async () => {
    const { events, port } = terminalPort();
    const errors: unknown[] = [];
    await runWithProcessWorkerQuiescence(port, { pid: 4 }, async () => {}, (error) => { errors.push(error); }, undefined,
      () => Promise.reject(new Error("drain failed")));
    expect(errors).toHaveLength(1);
    expect(events.slice(1)).toEqual([{ type: "kandelo_instances_drained" }, "close"]);
  });

  it("does not drain a realm kept for another process", async () => {
    const { events, port } = terminalPort();
    let drained = false;
    await expect(runWithProcessWorkerQuiescence(port, { pid: 4 }, async () => {}, () => {}, () => true,
      async () => { drained = true; })).resolves.toBe(true);
    expect(drained).toBe(false);
    expect(events).toEqual([{ type: "memory_quiescent", pid: 4, reusable: true }]);
  });
});
