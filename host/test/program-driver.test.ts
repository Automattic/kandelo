import { afterEach, describe, expect, it, vi } from "vitest";
import { PROGRAM_CONTROL } from "../src/generated/abi";
import { hostProcessFailureExitStatus } from "../src/program/trap-signals";
import { programDriverFixture, testThread } from "./support/program-driver-fixture";

// The order of steps, the waits and the exact/forced choice come from the
// real kernel. crates/runtime-core/src/program_control/tests.rs runs its
// decisions through every order of events; these tests cover what the driver
// makes of them.

const PID = 100;

afterEach(() => { vi.useRealTimers(); });

describe("ending a program", () => {
  it("publishes an exit at once and releases the memory after the fence", async () => {
    const f = await programDriverFixture();
    const image = f.run(PID);
    const done = f.driver.exited(PID, 3);
    expect(f.log).toEqual([`exit ${PID} 3`]);
    expect(f.driver.hasEnded(image)).toBe(true);
    expect(f.driver.endingCount).toBe(1);
    await vi.waitFor(() => expect(f.kernel.killBlockedProcessForTeardown).toHaveBeenCalledWith(PID, image.memory));
    expect(image.released).toBeUndefined();
    image.workerQuiescence!.settle();
    await done;
    expect(f.log).toEqual([
      `exit ${PID} 3`, `end ${PID}`, `gone ${PID}`, `release ${PID}`, `detached ${PID}`,
    ]);
    expect(f.kernel.deactivateProcess).toHaveBeenCalledExactlyOnceWith(PID, image.memory);
    expect(f.results).toMatchObject([{ exact: true, superseded: false, reason: "exit" }]);
    expect(f.images.has(PID)).toBe(false);
    expect(f.driver.endingCount).toBe(0);
  });

  it("counts the memory as forced when no fence comes", async () => {
    const f = await programDriverFixture();
    const image = f.run(PID);
    const started = performance.now();
    await f.driver.exited(PID, 0);
    expect(performance.now() - started).toBeGreaterThan(80);
    expect(f.log).toContain(`end ${PID}`);
    expect(image.released).toBe(true);
    expect(f.results).toContainEqual(expect.objectContaining({ exact: false }));
  });

  it.each([
    ["noMoreCalls", "no-more-calls"], ["forced", "forced"],
  ] as const)("passes on why the kernel says a Worker had to be ended: %s", async (outcome, why) => {
    const f = await programDriverFixture();
    f.run(PID);
    // No guest runs here, so the kernel itself cannot tell. See
    // `channel-request-kernel.test.ts` for how it does.
    const report = f.kernel.programReport.bind(f.kernel);
    f.kernel.programReport = (facts, perform) => report(facts, (effects) => perform(effects.map((effect) =>
      effect.kind === PROGRAM_CONTROL.effects.finished ? { ...effect, a: PROGRAM_CONTROL.outcomes[outcome] } : effect)));
    await f.driver.exited(PID, 0);
    expect(f.results).toContainEqual(expect.objectContaining({ exact: false }));
    expect(f.observed.at(-1)).toMatchObject({ kind: "retired", leaseDisposition: why });
  });

  it("does not wait for a Worker that was never constructed", async () => {
    const f = await programDriverFixture();
    const image = f.run(PID, false);
    await f.driver.exited(PID, 0);
    expect(image.released).toBe(true);
    expect((image.worker as { start?(): boolean }).start?.()).toBe(false);
  });

  it("ends threads before the main Worker", async () => {
    const f = await programDriverFixture();
    const image = f.run(PID);
    const [first, second] = [testThread(101), testThread(102)];
    f.threads.set(PID, [first, second]);
    const done = f.driver.exited(PID, 0);
    for (const worker of [second, image, first]) worker.workerQuiescence!.settle();
    await done;
    expect(f.log.filter((line) => /^(end|gone)/.test(line))).toEqual([
      "end 101", "end 102", "gone 101", "gone 102", `end ${PID}`, `gone ${PID}`,
    ]);
    expect(image.released).toBe(true);
  });

  it("ends one Worker at a time while a fence is missing", async () => {
    const f = await programDriverFixture();
    const image = f.run(PID);
    f.threads.set(PID, [testThread(101), testThread(102)]);
    image.workerQuiescence!.settle();
    await f.driver.exited(PID, 0);
    expect(f.log.filter((line) => /^(end|gone)/.test(line))).toEqual([
      "end 101", "gone 101", "end 102", "gone 102", `end ${PID}`, `gone ${PID}`,
    ]);
    expect(image.released).toBe(true);
    expect(f.results).toContainEqual(expect.objectContaining({ exact: false }));
  });

  it("has the kernel record a failure, and ignores what follows it", async () => {
    const f = await programDriverFixture();
    const image = f.run(PID);
    const status = hostProcessFailureExitStatus("memoryFault");
    image.workerQuiescence!.settle();
    const done = f.driver.failed(PID, image, "memoryFault", status);
    void f.driver.exited(PID, 0);
    void f.driver.failed(PID, image, "workerLost", 1);
    await done;
    expect(f.kernel.notifyHostProcessCrashed).toHaveBeenCalledExactlyOnceWith(PID, "memoryFault", undefined);
    expect(f.log.filter((line) => line.startsWith("exit"))).toEqual([`exit ${PID} ${status}`]);
    expect(f.results).toMatchObject([{ reason: "trap" }]);
    await f.driver.failed(PID, image, "workerLost", 1);
    expect(f.results).toHaveLength(1);
  });

  it.each([true, false])("publishes the exit of a child that gets no image once (it ended first: %s)", async (first) => {
    const f = await programDriverFixture();
    f.driver.launching(PID);
    if (first) await f.driver.exited(PID, 137);
    expect(f.log).toEqual([]);
    f.driver.unstarted(PID);
    if (!first) await f.driver.exited(PID, 137);
    await f.driver.exited(PID, 137);
    expect(f.log).toEqual([`exit ${PID} 137`, `detached ${PID}`]);
  });
});

describe("exec", () => {
  /** The kernel lets the new image start once it knows of the last Worker. */
  const stopped = (log: string[]) => vi.waitFor(() => expect(log).toContain(`gone ${PID}`));

  it("keeps the old memory until the new image is registered", async () => {
    const f = await programDriverFixture();
    const old = f.run(PID);
    f.driver.replaced(PID, old, true);
    old.workerQuiescence!.settle();
    await stopped(f.log);
    expect(f.log).toEqual([`end ${PID}`, `gone ${PID}`]);
    expect(old.released).toBeUndefined();
    expect(f.driver.endingCount).toBe(0);
    const next = f.run(PID);
    expect(await f.driver.succeeded(PID, old)).toMatchObject({ exact: true, superseded: true });
    expect(old.released).toBe(true);
    expect(f.images.get(PID)).toBe(next);
    expect(f.kernel.deactivateProcess).not.toHaveBeenCalled();
    expect(f.log.some((line) => /^(exit|detached)/.test(line))).toBe(false);
  });

  it("waits for a Worker that has not said that it left, but not for ever", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const f = await programDriverFixture();
    const old = f.run(PID);
    f.driver.replaced(PID, old, true);
    await vi.advanceTimersByTimeAsync(4900);
    expect(f.log).toEqual([]);
    await vi.advanceTimersByTimeAsync(200);
    expect(f.log).toEqual([`end ${PID}`, `gone ${PID}`]);
    f.run(PID);
    expect(await f.driver.succeeded(PID, old)).toMatchObject({ exact: false });
  });

  it("counts a thread that had left before", async () => {
    const f = await programDriverFixture();
    const old = f.run(PID);
    const thread = testThread(101);
    f.threads.set(PID, [thread]);
    for (const fence of [old.workerQuiescence!, thread.workerQuiescence]) fence.settle();
    f.driver.replaced(PID, old, true);
    await stopped(f.log);
    f.run(PID);
    expect(await f.driver.succeeded(PID, old)).toMatchObject({ exact: true });
  });

  it("ends the process with the old image if it is killed in between", async () => {
    const f = await programDriverFixture();
    const old = f.run(PID);
    old.workerQuiescence!.settle();
    f.driver.replaced(PID, old, true);
    await stopped(f.log);
    await f.driver.exited(PID, 137, "signal", old);
    expect(f.log).toEqual([
      `end ${PID}`, `gone ${PID}`, `exit ${PID} 137`, `release ${PID}`, `detached ${PID}`,
    ]);
  });
});

describe("a launch that failed", () => {
  it("gives up its memory without publishing or reaping anything", async () => {
    const f = await programDriverFixture();
    const image = f.run(PID, false);
    await f.driver.abandoned(PID, image, true);
    await f.driver.abandoned(PID, image, true);
    expect(f.kernel.unregisterProcess).toHaveBeenCalledOnce();
    expect(f.log).toEqual([`end ${PID}`, `gone ${PID}`, `release ${PID}`]);
  });

  it("can have got no further than its memory", async () => {
    const f = await programDriverFixture();
    const { program, memory, memoryLease } = f.run(PID);
    f.images.clear();
    await f.driver.abandoned(PID, { program, memory, memoryLease });
    expect(f.log).toEqual([`release ${PID}`]);
  });
});

describe("a forced end", () => {
  it("is a death by SIGKILL with the embedder's status", async () => {
    const f = await programDriverFixture();
    const image = f.run(PID);
    const done = f.driver.terminate(PID, 143);
    expect(f.kernel.notifyHostProcessCrashed).toHaveBeenCalledExactlyOnceWith(PID, "hostTeardown", undefined);
    expect(f.log).toEqual([`exit ${PID} 143`]);
    void f.driver.exited(PID, 137);
    image.workerQuiescence!.settle();
    expect(await done).toMatchObject({ exact: true, reason: "signal" });
    expect(f.log.filter((line) => line.startsWith("exit"))).toHaveLength(1);
  });

  it("answers for a pid that nothing runs as", async () => {
    const f = await programDriverFixture();
    expect(await f.driver.terminate(PID, 0)).toBeUndefined();
  });
});

describe("shutdown", () => {
  it("wakes every program once and waits for all of them", async () => {
    const f = await programDriverFixture();
    const images = [1, 2, 3].map((pid) => f.run(pid));
    const done = f.driver.shutdown(f.images);
    for (const image of images) image.workerQuiescence!.settle();
    expect(await done).toBe(0);
    expect(f.kernel.beginKernelTeardown).toHaveBeenCalledOnce();
    expect(images.map(({ released }) => released)).toEqual([true, true, true]);
    expect(f.results.every(({ exact }) => exact)).toBe(true);
    expect(f.log.some((line) => line.startsWith("exit"))).toBe(false);
    expect(f.progress.at(-1)).toEqual([3, 3, false]);
    expect(f.images.size).toBe(0);
  });

  it("ends what does not leave by force", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    const f = await programDriverFixture();
    const stuck = f.run(1);
    f.run(2).workerQuiescence!.settle();
    const done = f.driver.shutdown(f.images);
    await vi.advanceTimersByTimeAsync(1600);
    expect(await done).toBe(0);
    expect(stuck.released).toBe(true);
    expect(f.results).toContainEqual(expect.objectContaining({ exact: false }));
    expect(f.progress.at(-1)).toEqual([2, 2, true]);
  });

  it("tries once more to detach what it could not, and says what is left", async () => {
    const f = await programDriverFixture();
    const refused = new Error("busy");
    for (const [pid, failures] of [[1, 1], [2, 2]] as const) {
      const image = f.run(pid);
      image.workerQuiescence!.settle();
      let left: number = failures;
      vi.mocked(f.kernel.deactivateProcess).mockImplementation(() => {
        if (left-- > 0) throw refused;
        return true;
      });
      await f.driver.exited(pid, 0);
      expect(image.released).toBeUndefined();
      expect(f.results.at(-1)).toMatchObject({ retained: { error: refused } });
      expect(await f.driver.shutdown([])).toBe(failures - 1);
      expect(image.released).toBe(failures === 1 ? true : undefined);
    }
    expect(f.diagnostics.length).toBeGreaterThan(0);
  });

  it("ends the Workers itself when no kernel is left", async () => {
    const f = await programDriverFixture();
    const image = f.run(1);
    f.threads.set(1, [testThread(2)]);
    Object.defineProperty(f.kernel, "canReportPrograms", { value: false });
    expect(await f.driver.shutdown(f.images)).toBe(1);
    expect(f.log.filter((line) => line.startsWith("gone")).sort()).toEqual(["gone 1", "gone 2"]);
    expect(image.released).toBeUndefined();
  });

  it("has nothing to do for an empty computer", async () => {
    const f = await programDriverFixture();
    expect(await f.driver.shutdown([])).toBe(0);
    expect(f.kernel.beginKernelTeardown).not.toHaveBeenCalled();
  });
});
