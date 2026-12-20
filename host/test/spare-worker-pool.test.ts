import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { SpareWorkerPool } from "../src/spare-worker-pool";

interface FakeWorker {
  id: number;
  fail: () => void;
  discarded: boolean;
}

function fakePool(size = 2, options: { throwOn?: number } = {}) {
  const started: FakeWorker[] = [];
  const pool = new SpareWorkerPool<FakeWorker>(
    size,
    (failed) => {
      if (started.length + 1 === options.throwOn) {
        throw new Error("Worker constructor failed");
      }
      const worker = { id: started.length + 1, fail: failed, discarded: false };
      started.push(worker);
      return worker;
    },
    (worker) => { worker.discarded = true; },
  );
  return { pool, started };
}

describe("SpareWorkerPool", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("starts no spare before the first take", () => {
    const { pool, started } = fakePool();
    expect(pool.take()).toBeUndefined();
    expect(started).toEqual([]);
  });

  it("refills to its size on a later task and hands spares out in start order", () => {
    const { pool, started } = fakePool();
    pool.take();
    expect(started).toHaveLength(0);
    vi.runAllTimers();
    expect(started.map((worker) => worker.id)).toEqual([1, 2]);

    expect(pool.take()?.id).toBe(1);
    expect(started).toHaveLength(2);
    vi.runAllTimers();
    expect(started).toHaveLength(3);
    expect(pool.take()?.id).toBe(2);
    expect(pool.take()?.id).toBe(3);
  });

  it("discards a spare that failed before a launch took it", () => {
    const { pool, started } = fakePool();
    pool.take();
    vi.runAllTimers();
    started[0].fail();

    expect(pool.take()?.id).toBe(2);
    expect(started[0].discarded).toBe(true);
    expect(started[1].discarded).toBe(false);
  });

  it("returns nothing when every spare failed", () => {
    const { pool, started } = fakePool();
    pool.take();
    vi.runAllTimers();
    for (const worker of started) worker.fail();

    expect(pool.take()).toBeUndefined();
    expect(started.every((worker) => worker.discarded)).toBe(true);
  });

  it("stays short when a Worker constructor throws", () => {
    const { pool, started } = fakePool(2, { throwOn: 2 });
    pool.take();
    expect(() => vi.runAllTimers()).not.toThrow();
    expect(started.map((worker) => worker.id)).toEqual([1]);
    expect(pool.take()?.id).toBe(1);
  });

  it("hands out a given Worker first and keeps at most twice its size", () => {
    const { pool, started } = fakePool();
    pool.take();
    vi.runAllTimers();
    const given = [10, 11, 12].map((id) => ({ id, fail: () => {}, discarded: false }));

    expect(pool.give(given[0], () => {})).toBe(true);
    expect(pool.give(given[1], () => {})).toBe(true);
    // Two started spares and two given Workers fill a pool of size 2.
    expect(pool.give(given[2], () => {})).toBe(false);

    expect(pool.take()?.id).toBe(11);
    expect(pool.take()?.id).toBe(10);
    expect(pool.take()?.id).toBe(started[0].id);
  });

  it("discards a given Worker that failed while it waited", () => {
    const { pool } = fakePool();
    const given = { id: 10, fail: () => {}, discarded: false };
    pool.give(given, (failed) => { given.fail = failed; });
    given.fail();

    expect(pool.take()).toBeUndefined();
    expect(given.discarded).toBe(true);
  });

  it("refuses a given Worker after dispose", () => {
    const { pool } = fakePool();
    void pool.dispose();
    expect(pool.give({ id: 10, fail: () => {}, discarded: false }, () => {})).toBe(false);
  });

  it("ends its spares on dispose and starts no more", () => {
    const { pool, started } = fakePool();
    pool.take();
    vi.runAllTimers();
    void pool.dispose();

    expect(started.every((worker) => worker.discarded)).toBe(true);
    expect(pool.take()).toBeUndefined();
    vi.runAllTimers();
    expect(started).toHaveLength(2);
  });

  it("resolves dispose only once every spare has ended", async () => {
    const ends: Array<() => void> = [];
    const failures: boolean[] = [];
    let id = 0;
    const pool = new SpareWorkerPool<{ id: number; fail?: () => void }>(
      2,
      (failed) => ({ id: ++id, fail: failed }),
      (_worker, failed) => {
        failures.push(failed);
        return new Promise<void>((resolve) => ends.push(resolve));
      },
    );
    pool.take();
    vi.runAllTimers();
    let disposed = false;
    const disposal = pool.dispose().then(() => { disposed = true; });

    expect(failures).toEqual([false, false]);
    ends[0]();
    await Promise.resolve();
    expect(disposed).toBe(false);
    ends[1]();
    await disposal;
    expect(disposed).toBe(true);
  });

  it("tells discard which spares already failed", () => {
    const failures: boolean[] = [];
    const workers: { fail: () => void }[] = [];
    const pool = new SpareWorkerPool<{ fail: () => void }>(
      2,
      (failed) => { const worker = { fail: failed }; workers.push(worker); return worker; },
      (_worker, failed) => { failures.push(failed); },
    );
    pool.take();
    vi.runAllTimers();
    workers[1].fail();
    void pool.dispose();
    expect(failures).toEqual([false, true]);
  });

  it("cancels a scheduled refill on dispose", () => {
    const { pool, started } = fakePool();
    pool.take();
    void pool.dispose();
    vi.runAllTimers();
    expect(started).toEqual([]);
  });
});
