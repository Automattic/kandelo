import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ComputerWorker, type WorkerPlatform } from "../src/kernel/computer-worker";
import type { KernelDriver } from "../src/kernel/driver";
import type { LaunchedImage } from "../src/kernel/program-launcher";
import { startComputer, type ComputerPlatform, type StartMessage } from "../src/kernel/start-computer";
import { StorageCloseLedger } from "../src/kernel/storage-close-ledger";
import { OlderComputerError, UnconfirmedDiskError } from "../src/vfs/saved-computer";

vi.mock("../src/kernel/start-computer", () => ({ startComputer: vi.fn() }));

type Start = StartMessage<unknown, unknown>;
type Sent = { type: string; [field: string]: unknown };

const START = { type: "init", config: {} } as Start;

function computer(own: Partial<WorkerPlatform<LaunchedImage, Start, Sent>> = {}) {
  const sent: Sent[] = [];
  const die = vi.fn();
  const failPersistenceWriter = vi.fn();
  const worker: ComputerWorker<LaunchedImage, Start, Sent> = new ComputerWorker({
    send: (message) => { sent.push(message as Sent); },
    storage: new StorageCloseLedger(),
    programs: {
      publishExit: (pid, _image, status) => worker.post({ type: "exit", pid, status }),
      imageFields: () => ({}), terminationProvesQuiescence: true, tracing: () => false, wantsTestFault: () => false,
    },
    prepare: async () => ({} as never),
    started: () => worker.post({ type: "ready" }),
    openTemporary: () => { throw new Error("not used"); },
    writeFile: () => { throw new Error("not used"); },
    cancel() {},
    close: async () => {},
    die,
    ...own,
  });
  const kernel = { sessionLinks: { dispose: vi.fn() }, failPersistenceWriter } as unknown as KernelDriver;
  /** What `startComputer` does here. */
  const starting = (rest: (platform: ComputerPlatform) => void | Promise<void> = () => {}) =>
    vi.mocked(startComputer).mockImplementation(async (_message, _runtime, platform) => {
      platform.made({ kernel, workers: {} as never, services: { dispose() {} } as never });
      await rest(platform);
    });
  return { worker, sent, die, failPersistenceWriter, starting };
}

const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

beforeEach(() => { vi.spyOn(console, "error").mockImplementation(() => {}); });
afterEach(() => { vi.restoreAllMocks(); });

describe("the kernel Worker of both hosts", () => {
  it("says that it is ready once the computer has started", async () => {
    const { worker, sent, starting } = computer();
    let go!: () => void;
    starting(() => new Promise<void>((resolve) => { go = resolve; }));
    worker.receive(START);
    await settled();
    expect(worker.ready).toBe(false);
    expect(sent).toEqual([]);
    go();
    await settled();
    expect(worker.ready).toBe(true);
    expect(sent).toEqual([{ type: "ready" }]);
  });

  it("says why the computer did not start, also if cleaning up fails", async () => {
    const startFailed = vi.fn(async () => { throw new Error("a file is still open"); });
    const { worker, sent, starting } = computer({ startFailed });
    starting(() => { throw new OlderComputerError(); });
    worker.receive(START);
    await settled();
    expect(startFailed).toHaveBeenCalledOnce();
    expect(sent).toEqual([{
      type: "init_error", recovery: "older-computer", error: expect.stringContaining("saved by an earlier version"),
    }]);
    expect(worker.ready).toBe(false);
  });

  it("writes nothing more to a disk that did not confirm a write", async () => {
    const { worker, sent, starting, failPersistenceWriter } = computer();
    const error = new UnconfirmedDiskError("no answer");
    starting(() => { throw error; });
    worker.receive(START);
    await settled();
    expect(failPersistenceWriter).toHaveBeenCalledWith(error);
    expect(sent.map(({ type }) => type)).toEqual(["init_error"]);
  });

  it("ends itself and its programs once if the kernel fails", async () => {
    const { worker, sent, die, starting } = computer();
    let fatal!: (error: Error) => void;
    starting((platform) => { fatal = platform.fatal; });
    worker.receive(START);
    await settled();
    const terminateAll = vi.spyOn(worker.runtime, "terminateAll");
    fatal(new Error("unreachable"));
    fatal(new Error("and again"));
    expect(sent.slice(1)).toEqual([
      { type: "host_diagnostic", pid: 0, source: "kernel fatal", message: expect.stringContaining("fatal kernel instance failure") },
      { type: "kernel_fatal", error: expect.stringContaining("unreachable") },
    ]);
    expect(terminateAll).toHaveBeenCalledOnce();
    expect(die).toHaveBeenCalledOnce();
    expect(worker.ready).toBe(false);
  });

  it("reports a message that it does not know", () => {
    const { worker, sent } = computer();
    worker.receive({ type: "from_the_future" } as never);
    expect(sent).toEqual([{
      type: "host_diagnostic", pid: 0, source: "worker protocol", message: expect.stringContaining("from_the_future"),
    }]);
  });

  it("keeps the output of an owned job from the owner's terminal", () => {
    const { worker, sent } = computer();
    vi.spyOn(worker.runtime.jobs, "output").mockImplementation((pid) => pid === 7);
    worker.post({ type: "stdout", pid: 7, data: new Uint8Array(1) });
    worker.post({ type: "stderr", pid: 8, data: new Uint8Array(1) });
    expect(sent.map(({ pid }) => pid)).toEqual([8]);
  });
});
