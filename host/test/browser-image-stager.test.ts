import { afterEach, describe, expect, it, vi } from "vitest";
import type { ImageStagerRequest, ImageStagerResponse } from "../../apps/browser-demos/pages/kandelo/kernel-host/image-stager-protocol";

const { workers } = vi.hoisted(() => ({ workers: [] as Array<{
  sent: ImageStagerRequest[];
  onmessage: ((event: MessageEvent<ImageStagerResponse>) => void) | null;
  onerror: ((event: ErrorEvent) => void) | null;
  onmessageerror: (() => void) | null;
  waitFor(type: ImageStagerRequest["type"]): Promise<ImageStagerRequest>;
  reply(message: ImageStagerResponse): void;
  terminate: ReturnType<typeof vi.fn>;
}> }));
vi.mock("../src/vfs/opfs-file-reference", () => ({ referenceOpfsFile: async () => ({ path: ["probe.vfs"] }) }));

vi.mock("../../apps/browser-demos/pages/kandelo/kernel-host/image-stager-worker.ts?worker", () => ({ default: class {
  sent: ImageStagerRequest[] = [];
  onmessage: ((event: MessageEvent<ImageStagerResponse>) => void) | null = null;
  onerror: ((event: ErrorEvent) => void) | null = null;
  onmessageerror: (() => void) | null = null;
  terminate = vi.fn();
  private waiters: Array<{ type: ImageStagerRequest["type"]; resolve: (message: ImageStagerRequest) => void }> = [];
  constructor() { workers.push(this); }
  postMessage(message: ImageStagerRequest) {
    this.sent.push(message);
    const index = this.waiters.findIndex(waiter => waiter.type === message.type);
    if (index >= 0) this.waiters.splice(index, 1)[0].resolve(message);
  }
  waitFor(type: ImageStagerRequest["type"]): Promise<ImageStagerRequest> {
    const message = this.sent.find(message => message.type === type);
    return message === undefined ? new Promise(resolve => this.waiters.push({ type, resolve })) : Promise.resolve(message);
  }
  reply(message: ImageStagerResponse) { this.onmessage?.({ data: message } as MessageEvent<ImageStagerResponse>); }
} }));

import { MAX_STAGER_MODULE_BYTES, stageSourceImageFile, UnprovenStagingError } from "../../apps/browser-demos/pages/kandelo/kernel-host/image-stager";

const file = {} as FileSystemFileHandle;
const moduleBytes = new Uint8Array([0, 97, 115, 109]);
async function* none(): AsyncIterable<Uint8Array> {}

afterEach(() => { workers.length = 0; vi.useRealTimers(); });

describe("the page's side of image staging", () => {
  it.each(["closed", "unproven", "early"] as const)("source staging requires EOF and physical close proof: %s", async scenario => {
    async function* chunks() { yield Uint8Array.of(11, 17, 23); }
    const pending = stageSourceImageFile(file, moduleBytes, 100, chunks());
    await vi.waitFor(() => expect(workers).toHaveLength(1));
    const worker = workers[0];
    expect(worker.sent[0]).toMatchObject({ file: { path: ["probe.vfs"] } });
    const firstInput = worker.waitFor("input");
    worker.reply({ type: "input-needed" });
    expect(await firstInput).toEqual({ type: "input", bytes: Uint8Array.of(11, 17, 23) });
    if (scenario !== "early") {
      worker.sent.length = 0;
      const end = worker.waitFor("input");
      worker.reply({ type: "input-needed" });
      expect(await end).toEqual({ type: "input", bytes: null });
    }
    if (scenario === "unproven") {
      worker.reply({ type: "error", closed: false, message: "close failed" });
      await expect(pending).rejects.toBeInstanceOf(UnprovenStagingError);
    } else {
      worker.reply({ type: "staged", closed: true, length: 3, imageSha256: "ab".repeat(32) });
      if (scenario === "early") await expect(pending).rejects.toThrow("before consuming the input stream");
      else await expect(pending).resolves.toEqual({ length: 3, imageSha256: "ab".repeat(32) });
    }
    expect(worker.terminate).toHaveBeenCalledOnce();
  });

  it.each([false, true])("snapshots a small yielded view instead of retaining its large backing (%s)", async shared => {
    let original: Uint8Array | undefined;
    let supplied = false;
    const chunks = { [Symbol.asyncIterator]: () => ({ next: async () => {
      if (supplied) return { done: true as const, value: undefined };
      supplied = true;
      const buffer = shared ? new SharedArrayBuffer(2 * 1024 * 1024) : new ArrayBuffer(2 * 1024 * 1024);
      original = new Uint8Array(buffer, 0, 128 * 1024).fill(19);
      return { done: false as const, value: original };
    } }) };
    const pending = stageSourceImageFile(file, moduleBytes, 128 * 1024, chunks);
    await vi.waitFor(() => expect(workers).toHaveLength(1));
    const worker = workers[0];
    worker.sent.length = 0;
    const first = worker.waitFor("input");
    worker.reply({ type: "input-needed" });
    const initial = await first;
    expect(initial.type === "input" && initial.bytes?.[0]).toBe(19);
    original!.fill(99);
    original = undefined;
    worker.sent.length = 0;
    const second = worker.waitFor("input");
    worker.reply({ type: "input-needed" });
    const next = await second;
    expect(next.type === "input" && next.bytes?.[0]).toBe(19);
    worker.sent.length = 0;
    const end = worker.waitFor("input");
    worker.reply({ type: "input-needed" });
    expect(await end).toEqual({ type: "input", bytes: null });
    worker.reply({ type: "staged", closed: true, length: 128 * 1024, imageSha256: "ab".repeat(32) });
    await expect(pending).resolves.toMatchObject({ length: 128 * 1024 });
  });

  it("cancels a pending input promise without waiting for it or permitting late messages", async () => {
    const controller = new AbortController();
    let returned = 0;
    let announce!: () => void;
    const entered = new Promise<void>(resolve => { announce = resolve; });
    const input: AsyncIterable<Uint8Array> = { [Symbol.asyncIterator]: () => ({
      next: () => { announce(); return new Promise(() => {}); },
      return: async () => { returned++; return { done: true, value: undefined }; },
    }) };
    const pending = stageSourceImageFile(file, moduleBytes, 31, input, { signal: controller.signal });
    await vi.waitFor(() => expect(workers).toHaveLength(1));
    const worker = workers[0];
    worker.reply({ type: "input-needed" });
    await entered;
    controller.abort();
    expect(worker.sent.at(-1)?.type).toBe("cancel");
    expect(worker.terminate).not.toHaveBeenCalled();
    worker.reply({ type: "error", message: "cancelled", closed: true });
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
    expect(returned).toBe(1);
    expect(worker.terminate).toHaveBeenCalledOnce();
  });

  it("never turns a cleanup timeout into proof that the target is safe to remove", async () => {
    vi.useFakeTimers();
    const controller = new AbortController();
    const pending = stageSourceImageFile(file, moduleBytes, 31, none(), { signal: controller.signal });
    const failure = expect(pending).rejects.toBeInstanceOf(UnprovenStagingError);
    await vi.waitFor(() => expect(workers).toHaveLength(1));
    controller.abort();
    await vi.advanceTimersByTimeAsync(5000);
    await failure;
    expect(workers[0].terminate).toHaveBeenCalledOnce();
  });

  it("retains an unproven target even if source iterator cleanup also throws", async () => {
    let announce!: () => void;
    const entered = new Promise<void>(resolve => { announce = resolve; });
    const input: AsyncIterable<Uint8Array> = { [Symbol.asyncIterator]: () => ({
      next: () => { announce(); return new Promise(() => {}); },
      return: () => { throw new Error("source close failed"); },
    }) };
    const pending = stageSourceImageFile(file, moduleBytes, 31, input);
    await vi.waitFor(() => expect(workers).toHaveLength(1));
    const worker = workers[0];
    worker.reply({ type: "input-needed" });
    await entered;
    worker.reply({ type: "error", message: "native close failed", closed: false });
    await expect(pending).rejects.toMatchObject({ retainTarget: true, name: "UnprovenStagingError" });
  });

  it("rejects an aborted request before creating a worker", async () => {
    const controller = new AbortController();
    controller.abort();
    await expect(stageSourceImageFile(file, moduleBytes, 31, none(), { signal: controller.signal }))
      .rejects.toMatchObject({ name: "AbortError" });
    expect(workers).toHaveLength(0);
  });

  it("rejects supersession before dispatch without waiting for a nonexistent handle close", async () => {
    let checks = 0;
    const failure = new Error("superseded before dispatch");
    await expect(stageSourceImageFile(file, moduleBytes, 31, none(), {
      assertCurrent: () => { if (++checks === 2) throw failure; },
    })).rejects.toBe(failure);
    expect(workers[0].sent).toEqual([]);
    expect(workers[0].terminate).toHaveBeenCalledOnce();
  });

  it("refuses an oversized module before it creates a worker", async () => {
    await expect(stageSourceImageFile(file, new Uint8Array(MAX_STAGER_MODULE_BYTES + 1), 31, none()))
      .rejects.toMatchObject({ code: "ENOMEM", errno: 12 });
    expect(workers).toHaveLength(0);
  });
});
