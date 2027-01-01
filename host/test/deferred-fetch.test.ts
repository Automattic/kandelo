import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it, vi } from "vitest";
import { ERRNO } from "../src/generated/abi";
import { deferredFetches, fetchErrno, imageReadFromContainer, type ResolutionKernel } from "../src/vfs/deferred-fetch";
import type { LazyDownloadEvent, LazyFetch } from "../src/vfs/lazy-download-event";
import { openNodeDeferredByteStorage } from "../src/vfs/node-deferred-byte-storage";
import { MAX_RESOLVED_STORE_IO_BYTES } from "../src/vfs/resolved-store";

/**
 * One try of a deferred file. How often to try, how long to wait and how long
 * a source may stay silent are the kernel's (`runtime-core::resolved`).
 */

function harness(fetcher: LazyFetch, options: Parameters<typeof deferredFetches>[2] = {}) {
  const pieces: number[][] = [];
  const events: Omit<LazyDownloadEvent, "t">[] = [];
  const ends: [request: number, status: number, retryAfterMs: number | undefined][] = [];
  let ended!: () => void;
  const kernel = {
    resolveData: vi.fn(async (_request: number, bytes: Uint8Array) => { pieces.push([...bytes]); return 0; }),
    resolveEnd: vi.fn(async (request: number, status: number, retryAfterMs?: number) => {
      ends.push([request, status, retryAfterMs]);
      ended();
      return 0;
    }),
  } satisfies ResolutionKernel;
  const fetches = deferredFetches(fetcher, () => kernel, {
    onProgress: ({ t: _t, ...event }) => { events.push(event); }, ...options,
  });
  const once = (request = 1, size = 8, reload = false) => {
    const done = new Promise<void>((resolve) => { ended = resolve; });
    const started = fetches.resolution.resolve(request, "file", size, reload);
    return { done, started };
  };
  return { ...fetches, kernel, pieces, events, ends, once };
}

const turns = () => new Promise((resolve) => setTimeout(resolve, 5));

it("hands over every byte in store-sized pieces and ends the try", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-resolved-store-test-"));
  const store = openNodeDeferredByteStorage(directory);
  const size = 96 * 1024 * 1024;
  let sent = 0;
  const response = new Response(new ReadableStream({
    pull(controller) {
      if (sent === size) return controller.close();
      // Network chunks larger than a store write.
      const bytes = new Uint8Array(3 * MAX_RESOLVED_STORE_IO_BYTES).fill(86);
      sent += bytes.byteLength;
      controller.enqueue(bytes);
    },
  }));
  const whole = vi.spyOn(response, "arrayBuffer").mockRejectedValue(new Error("whole resource read"));
  const { kernel, ends, once } = harness(async () => response);
  let written = 0;
  let largest = 0;
  kernel.resolveData.mockImplementation(async (_request, bytes) => {
    largest = Math.max(largest, bytes.byteLength);
    written += store.writeAt(written, bytes);
    return 0;
  });
  try {
    const { done, started } = once(1, size);
    expect(started).toBe(0);
    await done;
    expect(ends).toEqual([[1, 0, undefined]]);
    expect(whole).not.toHaveBeenCalled();
    expect(readdirSync(directory)).toEqual([]);
    expect([written, largest, kernel.resolveData.mock.calls.length])
      .toEqual([size, MAX_RESOLVED_STORE_IO_BYTES, size / MAX_RESOLVED_STORE_IO_BYTES]);
  } finally {
    store.close();
    rmSync(directory, { recursive: true, force: true });
  }
});

it.each([
  ["a busy server", { status: 503 }, -ERRNO.EAGAIN, undefined],
  ["a server that names a time", { status: 429, headers: { "retry-after": "2" } }, -ERRNO.EAGAIN, 2_000],
  ["a timeout of the server", { status: 408, headers: { "retry-after": "soon" } }, -ERRNO.EAGAIN, undefined],
  ["a file that is not there", { status: 404 }, -ERRNO.EIO, undefined],
  ["a file that is refused", { status: 403, headers: { "retry-after": "2" } }, -ERRNO.EIO, 2_000],
])("tells the kernel about %s and stops its body", async (_name, init, status, retryAfterMs) => {
  const cancel = vi.fn();
  const { ends, once, pieces } = harness(async () => new Response(new ReadableStream({ cancel }), init));
  await once().done;
  expect(ends).toEqual([[1, status, retryAfterMs]]);
  expect(cancel).toHaveBeenCalledOnce();
  expect(pieces).toEqual([]);
});

it("names what a platform's failures mean", () => {
  const coded = (code: string, cause?: unknown) => Object.assign(new Error(code, { cause }), { code });
  const named = (name: string) => Object.assign(new Error(name), { name });
  expect(fetchErrno(new TypeError("fetch failed"))).toBe(ERRNO.ECONNRESET);
  expect(fetchErrno(coded("wrapped", coded("ECONNREFUSED")))).toBe(ERRNO.ECONNRESET);
  expect(fetchErrno(named("TimeoutError"))).toBe(ERRNO.ETIMEDOUT);
  expect(fetchErrno(named("QuotaExceededError"))).toBe(ERRNO.ENOSPC);
  // An abort is final, also when the platform wraps it in a network failure.
  expect(fetchErrno(Object.assign(new TypeError("fetch failed"), { cause: named("AbortError") }))).toBe(ERRNO.EIO);
  expect(fetchErrno("closed asset is missing")).toBe(ERRNO.EIO);
  const loop: { cause?: unknown } = {};
  loop.cause = loop;
  expect(fetchErrno(loop)).toBe(ERRNO.EIO);
});

it("does not take the length of a compressed response for that of the file", async () => {
  const { ends, once, pieces } = harness(async () =>
    new Response("eight...", { headers: { "content-length": "28", "content-encoding": "gzip" } }));
  await once(1, 8).done;
  expect(ends).toEqual([[1, 0, undefined]]);
  expect(pieces).toHaveLength(1);
});

it("passes a reload to the fetcher as one that bypasses caches", async () => {
  const fetcher = vi.fn<LazyFetch>(async () => new Response("ok"));
  const { once } = harness(fetcher, { address: (uri) => `https://example.invalid/${uri}` });
  await once(1).done;
  await once(2, 8, true).done;
  expect(fetcher.mock.calls.map(([url, init]) => [url, init?.cache])).toEqual([
    ["https://example.invalid/file", undefined], ["https://example.invalid/file", "reload"],
  ]);
});

it("says when local work is done, and never tries to fetch when it fails", async () => {
  const order: string[] = [];
  const prepare = vi.fn(async () => { order.push("prepare"); });
  const { ends, kernel, once } = harness(async () => { order.push("fetch"); return new Response("ok"); }, { prepare });
  kernel.resolveData.mockImplementation(async (_request, bytes) => { order.push(`data ${bytes.byteLength}`); return 0; });
  const { done, started } = once(1);
  expect(started, "the kernel gives this work time of its own").toBe(600_000);
  await done;
  expect(order).toEqual(["prepare", "data 0", "fetch", "data 2"]);
  // Not a broken connection, whatever threw it.
  prepare.mockRejectedValueOnce(new TypeError("no build rule"));
  await once(2).done;
  expect(ends[1]).toEqual([2, -ERRNO.EIO, undefined]);
  expect(order).toHaveLength(4);
});

it("stops once the kernel refuses bytes, and does not end that try", async () => {
  const cancel = vi.fn();
  const { ends, kernel, once } = harness(async () => new Response(new ReadableStream({
    start(controller) { controller.enqueue(new Uint8Array(4)); }, cancel,
  })));
  kernel.resolveData.mockResolvedValue(-ERRNO.EFBIG);
  void once();
  await vi.waitFor(() => expect(cancel).toHaveBeenCalledOnce());
  await turns();
  expect(ends).toEqual([]);
  expect(kernel.resolveData).toHaveBeenCalledOnce();
});

it("drops what arrives after the kernel cancelled a try", async () => {
  let answer!: (response: Response) => void;
  let signal!: AbortSignal;
  const cancel = vi.fn();
  const { resolution, ends, pieces, once } = harness((_url, init) => {
    signal = init!.signal!;
    return new Promise((resolve) => { answer = resolve; });
  });
  void once();
  await turns();
  resolution.cancel(1);
  expect(signal.aborted).toBe(true);
  answer(new Response(new ReadableStream({ start(controller) { controller.enqueue(new Uint8Array(4)); }, cancel })));
  await vi.waitFor(() => expect(cancel).toHaveBeenCalled());
  expect([ends, pieces]).toEqual([[], []]);
});

it("stops a body whose fetcher does not", async () => {
  const cancel = vi.fn(() => new Promise<void>(() => {}));
  const { resolution, ends, once } = harness(async () => new Response(new ReadableStream({ cancel })));
  void once();
  await turns();
  resolution.cancel(1);
  expect(cancel).toHaveBeenCalled();
  await turns();
  expect(ends).toEqual([]);
});

it("ends what is under way when it closes, and starts nothing more", async () => {
  const { dispose, resolution, ends, once } = harness(() => new Promise(() => {}));
  void once(1);
  void once(2);
  await turns();
  dispose();
  expect(ends).toEqual([[1, -ERRNO.EIO, undefined], [2, -ERRNO.EIO, undefined]]);
  expect(resolution.resolve(3, "file", 8, false)).toBe(-ERRNO.EIO);
});

it("reports progress, and a failure only once the kernel gives up", async () => {
  const answers = [new Response(null, { status: 503 }), new Response("four", { headers: { "content-length": "4" } })];
  const { resolution, events, once } = harness(async () => answers.shift()!);
  const file = { id: "file", kind: "file", url: "file" };
  await once(1).done;
  expect(events).toEqual([{ ...file, status: "started", loadedBytes: 0 }]);
  await once(2).done;
  await turns();
  expect(events.slice(1)).toEqual([
    { ...file, status: "progress", loadedBytes: 4, totalBytes: 8 },
    { ...file, status: "complete", loadedBytes: 4 },
  ]);
  answers.push(new Response(null, { status: 503 }));
  await once(3).done;
  resolution.failed("file", ERRNO.EIO);
  resolution.failed("file", 0);
  expect(events.slice(-2).map((event) => event.error)).toEqual([
    "fetching file failed: HTTP 503", "Native VFS rejected the transfer: size or SHA-256 mismatch",
  ]);
});

it("reports progress when the percentage changes, not for each chunk", async () => {
  const size = 5_000;
  let sent = 0;
  const { events, once } = harness(async () => new Response(new ReadableStream({
    pull(controller) {
      if (sent === size) return controller.close();
      sent += 1;
      controller.enqueue(new Uint8Array(1));
    },
  })));
  await once(1, size).done;
  await turns();
  const progress = events.filter(({ status }) => status === "progress");
  expect(progress.map(({ loadedBytes }) => loadedBytes)).toEqual(Array.from({ length: 100 }, (_, i) => (i + 1) * size / 100));
  expect(events.at(-1)).toMatchObject({ status: "complete", loadedBytes: size });
});

it("lets no observer break a transfer", async () => {
  const { ends, once } = harness(async () => new Response("ok"), { onProgress: () => { throw new Error("observer"); } });
  await once().done;
  expect(ends).toEqual([[1, 0, undefined]]);
});

it("reads an image's bytes at a position", () => {
  const read = imageReadFromContainer(Uint8Array.of(1, 2, 3));
  const bytes = new Uint8Array(2);
  expect([read(1, bytes), ...bytes]).toEqual([2, 2, 3]);
  expect([read(2, bytes), read(3, bytes), read(-1, bytes)]).toEqual([1, 0, -ERRNO.EIO]);
});
