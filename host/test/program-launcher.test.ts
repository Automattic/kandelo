import { afterEach, describe, expect, it, vi } from "vitest";
import { ProcessMemoryCreatorGate } from "../src/kernel/process-memory-creator-gate";
import { MockWorkerHandle } from "../src/shared/worker-adapter";
import { CHILD, FIRST, PARENT, programRuntimeFixture } from "./support/program-runtime-fixture";
import { refusingSupervisor } from "./support/refusing-supervisor";

afterEach(() => { vi.restoreAllMocks(); });

const spawned = { type: "proc_event", kind: "spawn", pid: CHILD, ppid: PARENT };

describe.each(["spawn", "fork"] as const)("the child of a %s", (kind) => {
  it("runs once its memory is there and the kernel lets it", async () => {
    const h = await programRuntimeFixture();
    const launch = h[kind]();
    await h.startAsked;
    if (kind === "fork") h.mock.simulateMessage({ type: "fork_replay_ready", pid: CHILD });
    await launch;
    expect(h.log).toEqual([`register ${CHILD}`, "worker"]);
    expect(h.messages).toEqual([spawned]);
    expect(h.child!.memory).not.toBe(h.parent.memory);
    expect(h.workers[0].init).toMatchObject({ pid: CHILD, memory: h.child!.memory });
    expect(h.workers[0].init).not.toHaveProperty("ppid");
  });

  it("is not started when it ended while its memory was made, and its end is published", async () => {
    const h = await programRuntimeFixture();
    h.answers.lives = false;
    const launch = h[kind]();
    // The kernel reports the exit of a child that no image runs as yet.
    h.callbacks.onExit!(CHILD, 137);
    await launch;
    expect(h.exits).toEqual([[CHILD, 137]]);
    expect(h.workers).toEqual([]);
    expect(h.child).toBeUndefined();
    expect(h.memories.live.memories).toBe(1);
  });

  it("ends once when the host hears of its end only after the launch", async () => {
    const h = await programRuntimeFixture();
    h.answers.ended = 137;
    await h[kind]();
    expect(h.exits).toEqual([]);
    h.callbacks.onExit!(CHILD, 137);
    expect(h.exits).toEqual([[CHILD, 137]]);
    expect(h.workers).toEqual([]);
    expect(h.child).toBeUndefined();
    expect(h.memories.live.memories).toBe(1);
  });

  it("ends with the status that the host heard when it was reaped already", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    const h = await programRuntimeFixture();
    h.answers.reaped = true;
    const launch = h[kind]();
    h.callbacks.onExit!(CHILD, 137);
    expect(await launch).toBe(0);
    expect(h.exits).toEqual([[CHILD, 137]]);
    expect(h.workers).toEqual([]);
    expect(h.log).not.toContain(`kernel ends ${CHILD}`);
    expect(h.memories.live.memories).toBe(1);
    expect(log).not.toHaveBeenCalled();
  });

  it("gives everything back when the kernel does not take its memory", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const h = await programRuntimeFixture();
    vi.spyOn(h.kernel, "registerProcess" as never).mockImplementation((() => { throw new Error("another image"); }) as never);
    // Nothing of the first is in the way of another child.
    for (const _ of [1, 2]) {
      h.log.length = 0;
      if (kind === "fork") expect(await h.fork()).toBe(12);
      // The parent has the pid already, so the kernel ends the process.
      else expect([await h.spawn(), h.log.at(-1)]).toEqual([0, `kernel ends ${CHILD}`]);
      expect(h.memories.live.memories).toBe(1);
      expect(h.exits).toEqual([]);
    }
  });

  it("belongs to no job and is not announced once the computer shuts down", async () => {
    const h = await programRuntimeFixture();
    const inherit = vi.spyOn(h.runtime.jobs, "inherit");
    void h.runtime.creators.closeAndWait();
    expect(await h[kind]()).toBe(kind === "fork" ? 12 : 5);
    if (kind === "fork") expect(inherit).not.toHaveBeenCalled();
    expect(h.messages).toEqual([]);
    expect(h.workers).toEqual([]);
  });
});

describe("fork", () => {
  it("returns to the parent only when the child stands where it forked", async () => {
    const h = await programRuntimeFixture();
    let returned = false;
    const launch = h.fork().then((errno) => { returned = true; return errno; });
    await h.startAsked;
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(returned).toBe(false);
    h.mock.simulateMessage({ type: "fork_replay_ready", pid: CHILD });
    expect(await launch).toBe(0);
    expect(h.child).toBeDefined();
  });

  it("does not copy a memory that the parent no longer runs in", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const h = await programRuntimeFixture();
    vi.spyOn(h.memories, "forkClone").mockImplementation(async (_memory, _width, _pages, check) => {
      // Another thread's exec, while the fork waited for room.
      h.runtime.images.set(PARENT, { ...h.parent });
      check!();
      throw new Error("copied");
    });
    expect(await h.fork()).toBe(12);
    expect(h.workers).toEqual([]);
  });

  it("fails as a whole when the engine refuses the Worker", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    let refuse = false;
    const h = await programRuntimeFixture({ worker: () => {
      if (refuse) throw new Error("out of memory");
      return new MockWorkerHandle();
    } });
    refuse = true;
    expect(await h.fork()).toBe(11);
    expect(log.mock.calls[0][0]).toContain("Worker could not start: out of memory");
    expect(h.log).not.toContain(`kernel ends ${CHILD}`);
    expect(h.child).toBeUndefined();
  });

  it.each([true, false])("fails as a whole when the supervisor's engine refuses the Worker (Node.js: %s)", async (node) => {
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    const adapter = refusingSupervisor();
    let refuse = false;
    const h = await programRuntimeFixture({
      terminationProvesQuiescence: node, worker: () => refuse ? adapter.createWorker({}) : new MockWorkerHandle(),
    });
    refuse = true;
    for (const _ of [1, 2]) {
      expect(await h.fork()).toBe(11);
      expect(h.child).toBeUndefined();
      expect(h.exits).toEqual([]);
      // Nothing ran in the copy, so its memory is free at once.
      expect(h.memories.live.memories).toBe(1);
    }
    expect(log.mock.calls[0][0]).toContain("no more threads");
    // Only the parent hears of it.
    expect(h.messages).not.toContainEqual(expect.objectContaining({ type: "host_diagnostic" }));
  });

  it("is over, with no child to return, when the child ends before it stands there", async () => {
    const h = await programRuntimeFixture();
    const launch = h.fork();
    await h.startAsked;
    h.quiesce(h.child!);
    void h.runtime.programs.exited(CHILD, 137);
    expect(await launch).toBe(0);
    expect(h.exits).toEqual([[CHILD, 137]]);
    expect(h.memories.live.memories).toBe(1);
  });
});

it.each(["spawn", "exec"] as const)("the supervisor's engine refuses the Worker of a program: %s", async (kind) => {
  const adapter = refusingSupervisor();
  let refuse = false;
  const h = await programRuntimeFixture({ worker: () => refuse ? adapter.createWorker({}) : new MockWorkerHandle() });
  refuse = true;
  const pid = kind === "spawn" ? CHILD : PARENT;
  const launch = kind === "spawn" ? h.spawn() : h.exec();
  if (kind === "exec") h.quiesce(h.parent);
  expect(await launch).toBe(0);
  await vi.waitFor(() => expect(h.exits).toEqual([[pid, 128 + 9]]));
  expect(h.messages.filter(({ type }) => type === "host_diagnostic")).toEqual([expect.objectContaining({
    pid, status: 128 + 9, message: expect.stringMatching(new RegExp(`pid=${pid}: Worker could not start: .*no more threads`)),
  })]);
});

describe("a memory that cannot be made", () => {
  it.each(["a shutdown", "the same words from elsewhere", "the engine", "nothing"])("because of %s", async (cause) => {
    const h = await programRuntimeFixture();
    const { creators } = h.runtime;
    const closed = new ProcessMemoryCreatorGate();
    await closed.closeAndWait();
    const cancellation = closed.closedAdmissionCancellation("pending memory construction");
    const error = cause === "a shutdown" ? cancellation
      : cause === "nothing" ? undefined
        : new Error(cause === "the engine" ? "out of memory" : cancellation.message);
    vi.spyOn(h.memories, "fresh").mockRejectedValue(error);
    const log = vi.spyOn(console, "error").mockImplementation(() => {});
    expect(await h.spawn()).toBe(5);
    expect(h.memories.live.memories).toBe(1);
    if (cause === "a shutdown") return expect(log).not.toHaveBeenCalled();
    expect(log.mock.calls[0][0]).toBe("[kernel-worker] process memory allocation failed");
    expect(JSON.parse(log.mock.calls[0][1])).toMatchObject({
      operation: "posix_spawn", pid: CHILD, programs: [{ pid: PARENT, currentPages: 4, maximumPages: 4 }],
    });
    creators.assertOpen("another program");
  });
});

describe("vfork", () => {
  /** A child that stands where its parent called. */
  const running = async (options?: Parameters<typeof programRuntimeFixture>[0]) => {
    const h = await programRuntimeFixture(options);
    let result: number | "contained" | undefined;
    const launch = h.vfork().then((value) => { result = value; });
    await h.startAsked;
    h.mock.simulateMessage({ type: "fork_replay_ready", pid: CHILD });
    await new Promise((resolve) => setTimeout(resolve, 5));
    return { h, launch, child: h.child!, result: () => result };
  };

  it("gives the memory back when the child replaced its program", async () => {
    const { h, child, launch } = await running();
    const exec = h.exec(CHILD);
    h.quiesce(child);
    expect(await exec).toBe(0);
    await launch;
    expect(h.log).toContain("memory back");
    expect(h.child).not.toBe(child);
    expect(h.memories.live.memories).toBe(2);
    expect(h.exits).toEqual([]);
  });

  it("does not hold up a shutdown while the parent waits", async () => {
    const { h, child, launch } = await running();
    await h.runtime.creators.closeAndWait();
    h.quiesce(child);
    await h.runtime.programs.exited(CHILD, 0);
    await launch;
  });

  it("starts no child that ended before, and holds up neither the parent nor a shutdown", async () => {
    const h = await programRuntimeFixture();
    h.answers.ended = 137;
    expect(await h.vfork()).toBe(0);
    expect(h.log).toContain("memory back");
    expect(h.workers).toEqual([]);
    expect(h.memories.live).toMatchObject({ memories: 1, users: 1 });
    await h.runtime.creators.closeAndWait();
  });

  it("fails while the child cannot have touched the memory", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const h = await programRuntimeFixture();
    vi.spyOn(h.kernel, "registerProcess" as never).mockImplementation((() => { throw new Error("no room"); }) as never);
    expect(await h.vfork()).toBe(12);
    expect(h.log).not.toContain("memory back");
    expect(h.memories.live).toMatchObject({ memories: 1, users: 1 });
  });

  it("fails when the supervisor's engine refuses the Worker", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const adapter = refusingSupervisor();
    let refuse = false;
    const h = await programRuntimeFixture({
      terminationProvesQuiescence: false, worker: () => refuse ? adapter.createWorker({}) : new MockWorkerHandle(),
    });
    refuse = true;
    expect(await h.vfork()).toBe(11);
    expect(h.child).toBeUndefined();
    expect(h.exits).toEqual([]);
    expect(h.log).not.toContain("memory in doubt");
    expect(h.runtime.images.get(PARENT)).toBe(h.parent);
    expect(h.memories.live).toMatchObject({ memories: 1, users: 1 });
    await h.runtime.creators.closeAndWait();
  });

  it("lets the parent go on when the child failed on the way and proved that it left", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const h = await programRuntimeFixture();
    const launch = h.vfork();
    await h.startAsked;
    h.quiesce(h.child!);
    h.mock.simulateMessage({ type: "memory_quiescent", pid: CHILD, failure: { message: "no such frame", cause: "workerLost" } });
    expect(await launch).toBe(0);
    expect(h.runtime.images.get(PARENT)).toBe(h.parent);
  });

  it.each(["a Worker that may have come to life", "a child that never said it left"])(
    "ends parent and child after %s", async (cause) => {
      const log = vi.spyOn(console, "error").mockImplementation(() => {});
      let refuse = false;
      const options = { terminationProvesQuiescence: false, worker: () => {
        if (refuse) throw new Error("half started");
        return new MockWorkerHandle();
      } };
      const h = cause.startsWith("a Worker") ? await programRuntimeFixture(options) : (await running(options)).h;
      refuse = true;
      if (cause.startsWith("a Worker")) expect(await h.vfork()).toBe("contained");
      else await h.runtime.programs.exited(CHILD, 137);
      await vi.waitFor(() => expect(h.runtime.images.size).toBe(0));
      expect(h.log).toContain("memory in doubt");
      expect(h.exits.map(([pid]) => pid)).toContain(PARENT);
      expect(log.mock.calls.some(([line]) => String(line).includes("containing shared address space"))).toBe(true);
      await h.runtime.creators.closeAndWait();
    });

  it("keeps the parent waiting until the child ended, and gives the memory back", async () => {
    const h = await programRuntimeFixture();
    let returned = false;
    const launch = h.vfork().then(() => { returned = true; });
    await h.startAsked;
    h.mock.simulateMessage({ type: "fork_replay_ready", pid: CHILD });
    await new Promise((resolve) => setTimeout(resolve, 5));
    const child = h.child!;
    expect(child.memory).toBe(h.parent.memory);
    expect(returned).toBe(false);
    h.quiesce(child);
    await h.runtime.programs.exited(CHILD, 0);
    await launch;
    expect(h.log).toContain("memory back");
    expect(h.runtime.images.get(PARENT)).toBe(h.parent);
  });
});

describe("exec", () => {
  it("replaces the image after the kernel committed it", async () => {
    const h = await programRuntimeFixture();
    const exec = h.exec();
    h.quiesce(h.parent);
    expect(await exec).toBe(0);
    // The old image shares its memory's last state while it still can, and
    // nothing of it is heard after the commit.
    expect(h.log).toEqual([`commit ${PARENT}`, `replaced ${PARENT}`,
      `register ${PARENT}`, "worker", `state of ${PARENT}`]);
    expect(h.runtime.intentionallyTerminated.has(h.parent.worker)).toBe(true);
    const next = h.runtime.images.get(PARENT)!;
    expect(next).not.toBe(h.parent);
    expect(h.messages.at(-1)).toEqual({ type: "proc_event", kind: "exec", pid: PARENT });
    expect(h.memories.live.memories).toBe(1);
  });

  it.each([["the kernel does not commit it", { commit: 7 }, 7], ["the process ended meanwhile", { lives: false }, 3]])(
    "leaves the old image alone when %s", async (_name, answer, errno) => {
      const h = await programRuntimeFixture();
      Object.assign(h.answers, answer);
      expect(await h.exec()).toBe(errno);
      expect(h.memories.live.memories).toBe(1);
      expect(h.runtime.images.get(PARENT)).toBe(h.parent);
      expect(h.runtime.intentionallyTerminated.has(h.parent.worker)).toBe(false);
      expect(h.workers).toEqual([]);
    });

  it("starts nothing when a signal ended the process with the commit", async () => {
    const h = await programRuntimeFixture();
    h.answers.ended = 143;
    const exec = h.exec();
    h.callbacks.onExit!(PARENT, 143);
    expect(await exec).toBe(0);
    expect(h.memories.live.memories).toBe(1);
    h.quiesce(h.parent);
    await vi.waitFor(() => expect(h.memories.live.memories).toBe(0));
    expect(h.exits).toEqual([[PARENT, 143]]);
    expect(h.workers).toEqual([]);
  });

  it("gives the new memory back when the process ends while its old program leaves", async () => {
    const h = await programRuntimeFixture();
    const exec = h.exec();
    await vi.waitFor(() => expect(h.log).toContain(`replaced ${PARENT}`));
    expect(h.memories.live.memories).toBe(2);
    h.answers.reaped = true;
    const ended = h.runtime.programs.terminate(PARENT, 137);
    // It does not wait for the Worker of the old program.
    await exec;
    expect(h.memories.live.memories).toBe(1);
    h.quiesce(h.parent);
    await ended;
    expect(h.exits).toEqual([[PARENT, 137]]);
    expect(h.workers).toEqual([]);
    expect(h.runtime.images.size).toBe(0);
    expect(h.memories.live.memories).toBe(0);
    // Each of the two memories ended once.
    const over = h.facts.filter(({ kind }) => kind === "memoryEnded").map(({ program }) => program);
    expect([over.length, new Set(over).size]).toEqual([2, 2]);
    expect(h.messages.filter(({ type }) => type === "host_diagnostic")).toEqual([]);
  });

  // Another thread can enter the kernel between its word and the host's call.
  it.each([
    ["ended", () => ({ ended: true })],
    ["is one the kernel cannot say anything about", () => { throw new Error("no such process"); }],
  ])("gives the new memory back when the process %s just before the start", async (_name, answer) => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const h = await programRuntimeFixture();
    const refuses = answer.toString().includes("throw");
    vi.spyOn(h.kernel, "registerProcess" as never).mockImplementation((() => {
      h.callbacks.onExit!(PARENT, 137);
      return answer();
    }) as never);
    const exec = h.exec();
    h.quiesce(h.parent);
    await exec;
    await vi.waitFor(() => expect(h.memories.live.memories).toBe(0));
    expect(h.exits).toEqual([[PARENT, 137]]);
    expect(h.workers).toEqual([]);
    expect(h.runtime.images.size).toBe(0);
    expect(h.messages.filter(({ type }) => type === "host_diagnostic")).toHaveLength(refuses ? 1 : 0);
  });

  it("ends the process when the new image cannot be started", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const h = await programRuntimeFixture();
    vi.spyOn(h.kernel, "registerProcess" as never).mockImplementation((() => { throw new Error("no room"); }) as never);
    const exec = h.exec();
    h.quiesce(h.parent);
    expect(await exec).toBe(0);
    await vi.waitFor(() => expect(h.exits).toEqual([[PARENT, 139]]));
    expect(h.workers).toEqual([]);
    expect(h.messages).toContainEqual(expect.objectContaining({
      type: "host_diagnostic", pid: PARENT, source: "exec post-commit transition",
    }));
  });
});

describe("the first program of a process", () => {
  it("runs once the kernel found and committed it", async () => {
    const h = await programRuntimeFixture();
    expect(await h.first()).toMatchObject({ requestId: 9, result: FIRST });
    expect(h.runtime.images.get(FIRST)).toBeDefined();
    expect(h.memories.live.memories).toBe(2);
  });

  it.each([
    ["ENOENT: /bin/first (errno 2)", 2, "", "find"],
    ["PreparedExecTargetError: the program is not runnable: ABI 49, expected 50 (errno 8)", 8, "ABI 49, expected 50", "find"],
    ["PreparedExecTargetError: the kernel could not start the program (errno 13)", 13, "", "commit"],
  ] as const)("tells the embedder %s", async (error, errno, reason, stage) => {
    const h = await programRuntimeFixture();
    expect(await h.first(errno, reason, stage)).toMatchObject({ requestId: 9, error });
    // Its process went with the refusal.
    expect(h.log).not.toContain(`remove ${FIRST}`);
    expect(h.workers).toEqual([]);
    expect(h.memories.live.memories).toBe(1);
  });
});

it("names a program by the number of its launch from its start to its end", async () => {
  const h = await programRuntimeFixture();
  await h.spawn();
  const exec = h.exec(CHILD);
  h.quiesce(h.child!);
  expect(await exec).toBe(0);
  const last = h.runtime.programs.terminate(CHILD, 137);
  h.quiesce(h.child!);
  await last;
  const [parent, first, second] = h.registered;
  expect(h.registered.map(([pid]) => pid)).toEqual([PARENT, CHILD, CHILD]);
  expect(new Set([parent, first, second].map(([, program]) => program)).size).toBe(3);
  expect(h.ended).toEqual([first, second]);
});

it("reports starts and ends of images only when asked to", async () => {
  for (const observed of [false, true]) {
    const h = await programRuntimeFixture();
    if (observed) h.runtime.observe();
    await h.spawn();
    expect(h.messages.filter(({ type }) => type === "process_generation_event")).toEqual(observed
      ? [{ type: "process_generation_event", event: { kind: "admitted", pid: CHILD, executionId: 1 } }]
      : []);
  }
});

it("has the engine collect the memory of an ended memory group like that of a process", async () => {
  const h = await programRuntimeFixture();
  const press = vi.spyOn(h.memories, "pressCollector").mockReturnValue();
  h.callbacks.onGroupMemoryDropped!(3 * 65536);
  expect(press.mock.calls).toEqual([[3 * 65536]]);
});
