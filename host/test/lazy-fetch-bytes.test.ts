import { afterEach, describe, expect, it, vi } from "vitest";
import {
  LAZY_PREPARATION_TIMEOUT_MS,
  LAZY_TRANSFER_IDLE_TIMEOUT_MS,
  fetchLazyResourceBytes,
  streamLazyResourceBytes,
} from "../src/vfs/lazy-fetch-bytes";
import type { LazyFetch } from "../src/vfs/lazy-download-event";
import { buildRootfsResolution, type ResolutionKernel } from "../src/vfs/rootfs-lazy-archives";
import type { LazyDownloadEvent } from "../src/vfs/lazy-download-event";

/** Resolve through the native byte transport into a kernel that records what
 * it received and how the resolution ended. */
function resolveThrough(fetcher: LazyFetch, maxBytes: number, onProgress?: (event: LazyDownloadEvent) => void) {
  const received: number[] = [];
  const ends: number[] = [];
  let ended!: () => void;
  // The transport reports the outcome once the kernel has taken it.
  const done = new Promise<void>((resolve) => { ended = resolve; })
    .then(() => new Promise<void>((resolve) => { setTimeout(resolve, 0); }));
  const kernel: ResolutionKernel = {
    resolveData: async (_request, bytes) => { received.push(...bytes); return 0; },
    resolveRestart: async () => { received.length = 0; return 0; },
    resolveEnd: async (_request, status) => { ends.push(status); ended(); return 0; },
  };
  const { resolution } = buildRootfsResolution((uri, _size, _reload, sink, progress, signal) =>
    streamLazyResourceBytes(fetcher, uri, maxBytes, sink, progress, { signal }), () => kernel, onProgress);
  return { resolution, received, ends, done };
}

afterEach(() => vi.useRealTimers());
describe("native rootfs lazy transport retry policy", () => {
  it("reports streamed transfer progress without letting an observer break the read", async () => {
    const response = new Response(new ReadableStream({
      start(controller) {
        controller.enqueue(new Uint8Array([1, 2]));
        controller.enqueue(new Uint8Array([3]));
        controller.close();
      },
    }), { headers: { "content-length": "3" } });
    const events: Array<{ status: string; loadedBytes: number; totalBytes?: number }> = [];
    const { resolution, received, ends, done } = resolveThrough(async () => response, 3, event => {
      events.push(event);
      if (event.status === "progress") throw new Error("observer failure");
    });
    expect(resolution.resolve(1, "uri", 3, false)).toBe(0);
    await done;
    expect(ends).toEqual([0]);
    expect(received).toEqual([1, 2, 3]);
    expect(events.map(({ status, loadedBytes }) => [status, loadedBytes])).toEqual([
      ["started", 0], ["progress", 2], ["progress", 3], ["complete", 3],
    ]);
    expect(events.filter(event => event.status === "progress").every(event => event.totalBytes === 3)).toBe(true);
  });
  it("retries a transient HTTP response and discards its body before using later bytes", async () => {
    vi.useFakeTimers();
    let cancelled = false;
    const body = new ReadableStream({ cancel: () => { cancelled = true; } });
    const fetcher = vi.fn().mockResolvedValueOnce(new Response(body, { status: 502, headers: { "retry-after": "0" } }))
      .mockResolvedValueOnce(new Response(new Uint8Array([1, 2, 3])));
    const pending = fetchLazyResourceBytes(fetcher, "https://fixture.invalid/data");
    await vi.runAllTimersAsync();
    expect(await pending).toEqual(new Uint8Array([1, 2, 3]));
    expect(fetcher).toHaveBeenCalledTimes(2);
    expect(cancelled).toBe(true);
  });

  it("stops after three transient network failures", async () => {
    vi.useFakeTimers();
    const failure = new TypeError("network failure");
    const fetcher = vi.fn().mockRejectedValue(failure);
    const rejected = expect(fetchLazyResourceBytes(fetcher, "https://fixture.invalid/data")).rejects.toBe(failure);
    await vi.runAllTimersAsync();
    await rejected;
    expect(fetcher).toHaveBeenCalledTimes(3);
  });

  it.each([404, 403])("does not retry permanent HTTP %s", async (status) => {
    const fetcher = vi.fn().mockResolvedValue(new Response("denied", { status }));
    await expect(fetchLazyResourceBytes(fetcher, "https://fixture.invalid/data")).rejects.toThrow(`HTTP ${status}`);
    expect(fetcher).toHaveBeenCalledTimes(1);
  });

  it("keeps an abort wrapped in a network TypeError terminal", async () => {
    const failure = new TypeError("fetch aborted", { cause: new DOMException("cancelled", "AbortError") });
    const fetcher = vi.fn().mockRejectedValue(failure);
    await expect(fetchLazyResourceBytes(fetcher, "https://fixture.invalid/data")).rejects.toBe(failure);
    expect(fetcher).toHaveBeenCalledTimes(1);
  });

  it("caps an attacker-controlled Retry-After and does not retry valid bytes", async () => {
    vi.useFakeTimers();
    const fetcher = vi.fn().mockResolvedValueOnce(new Response("busy", { status: 429, headers: { "retry-after": "999999999" } }))
      .mockResolvedValueOnce(new Response(new Uint8Array([9])));
    const pending = fetchLazyResourceBytes(fetcher, "https://fixture.invalid/data");
    await vi.advanceTimersByTimeAsync(4_999);
    expect(fetcher).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(await pending).toEqual(new Uint8Array([9]));
    expect(fetcher).toHaveBeenCalledTimes(2);
  });
  it("cancels an oversized advertised body without reading or retrying it", async () => {
    let cancelled = false;
    const response = new Response(new ReadableStream({ cancel: () => { cancelled = true; } }),
      { headers: { "content-length": "9999" } });
    const fetcher = vi.fn().mockResolvedValue(response);
    await expect(fetchLazyResourceBytes(fetcher, "https://fixture.invalid/data", 3)).rejects.toThrow("byte bound 3");
    expect(cancelled).toBe(true);
    expect(fetcher).toHaveBeenCalledTimes(1);
  });

  it("bounds streamed bytes without Content-Length and preserves failure when cancel rejects", async () => {
    let cancelled = false;
    const response = new Response(new ReadableStream({
      start(controller) { controller.enqueue(new Uint8Array([1, 2])); controller.enqueue(new Uint8Array([3, 4])); },
      cancel() { cancelled = true; throw new TypeError("cleanup network failure"); },
    }));
    const fetcher = vi.fn().mockResolvedValue(response);
    await expect(fetchLazyResourceBytes(fetcher, "https://fixture.invalid/data", 3)).rejects.toThrow("byte bound 3");
    expect(cancelled).toBe(true);
    expect(fetcher).toHaveBeenCalledTimes(1);
  });

});

it("carries an explicit reload through the native byte transport", async () => {
  const fetcher = vi.fn().mockResolvedValue(new Response(new Uint8Array([1, 2, 3])));
  expect(await fetchLazyResourceBytes(fetcher, "https://fixture.invalid/data", 3, undefined,
    { cache: "reload" })).toEqual(new Uint8Array([1, 2, 3]));
  // The transfer's own abort signal (idle timeout, owner cancellation) rides
  // beside the cache mode on every fetch.
  expect(fetcher).toHaveBeenCalledWith("https://fixture.invalid/data", {
    cache: "reload",
    signal: expect.any(AbortSignal),
  });
});


it.each(["advertised", "streamed"])("ends the %s native-bound rejection as EFBIG with its cause", async (kind) => {
  const events: Array<{ status: string; error?: string }> = [];
  let cancelled = false;
  const fetcher = vi.fn(async () => new Response(new ReadableStream({
    start(controller) { if (kind === "streamed") controller.enqueue(new Uint8Array([1, 2, 3, 4])); },
    cancel() { cancelled = true; },
  }), kind === "advertised" ? { headers: { "content-length": "4" } } : {}));
  const { resolution, ends, done } = resolveThrough(fetcher, 3, event => events.push(event));
  expect(resolution.resolve(1, "font.bin", 3, false)).toBe(0);
  await done;
  // One attempt, ended as EFBIG: the kernel decides whether to resolve the
  // resource again bypassing caches.
  expect(ends).toEqual([-27]);
  expect(fetcher).toHaveBeenCalledTimes(1);
  expect(cancelled).toBe(true);
  expect(events.at(-1)).toMatchObject({ status: "error", error: expect.stringContaining("native byte bound 3") });
  expect(events.map(event => event.status)).not.toContain("complete");
});

it("preserves exhausted HTTP failure attribution without restarting failed reads", async () => {
  const events: Array<{ status: string; error?: string }> = [];
  const fetcher = vi.fn(async () => new Response("not found", { status: 404 }));
  const { resolution, ends, done } = resolveThrough(fetcher, 3, event => events.push(event));
  expect(resolution.resolve(1, "font.bin", 3, false)).toBe(0);
  await done;
  expect(ends).toEqual([-5]);
  expect(events.at(-1)).toMatchObject({ status: "error", error: expect.stringContaining("HTTP 404") });
  expect(fetcher).toHaveBeenCalledTimes(1);
});

describe("native rootfs lazy transport phases", () => {
  it("starts the transfer idle deadline only after preparation settles", async () => {
    vi.useFakeTimers();
    const prepare = vi.fn(() => new Promise<void>(resolve => setTimeout(resolve, 2 * LAZY_TRANSFER_IDLE_TIMEOUT_MS)));
    const fetcher = vi.fn(() => new Promise<Response>(() => {}));
    let failure: unknown;
    const pending = fetchLazyResourceBytes(fetcher, "programs/slow.wasm", 3, undefined, { prepare })
      .catch(error => { failure = error; });
    await vi.advanceTimersByTimeAsync(2 * LAZY_TRANSFER_IDLE_TIMEOUT_MS);
    expect(failure).toBeUndefined();
    expect(fetcher).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(LAZY_TRANSFER_IDLE_TIMEOUT_MS - 1);
    expect(failure).toBeUndefined();
    await vi.advanceTimersByTimeAsync(1);
    await pending;
    expect(failure).toMatchObject({ name: "TimeoutError", code: "ETIMEDOUT" });
    expect(String(failure)).toContain("made no progress");
    expect(vi.getTimerCount()).toBe(0);
  });

  it("fails a preparation that ignores cancellation at its own deadline", async () => {
    vi.useFakeTimers();
    const fetcher = vi.fn(async () => new Response(new Uint8Array([1])));
    let failure: unknown;
    const pending = fetchLazyResourceBytes(fetcher, "programs/wedged.wasm", 1, undefined, {
      prepare: () => new Promise<void>(() => {}),
    }).catch(error => { failure = error; });
    await vi.advanceTimersByTimeAsync(LAZY_PREPARATION_TIMEOUT_MS - 1);
    expect(failure).toBeUndefined();
    await vi.advanceTimersByTimeAsync(1);
    await pending;
    expect(failure).toMatchObject({ name: "TimeoutError", code: "ETIMEDOUT" });
    expect(String(failure)).toContain("preparation for programs/wedged.wasm");
    expect(fetcher).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("does not retry a failed preparation or fetch after it", async () => {
    const failure = new Error("no such package");
    const prepare = vi.fn(async () => { throw failure; });
    const fetcher = vi.fn(async () => new Response(new Uint8Array([1])));
    await expect(fetchLazyResourceBytes(fetcher, "programs/missing.wasm", 1, undefined, { prepare }))
      .rejects.toBe(failure);
    expect(prepare).toHaveBeenCalledTimes(1);
    expect(fetcher).not.toHaveBeenCalled();
  });

  it("times out a stalled body without a spool", async () => {
    vi.useFakeTimers();
    let cancelled = false;
    const fetcher = vi.fn(async () => new Response(new ReadableStream({
      start(controller) { controller.enqueue(new Uint8Array([1])); },
      cancel() { cancelled = true; },
    })));
    let failure: unknown;
    const pending = fetchLazyResourceBytes(fetcher, "https://fixture.invalid/data", 4, undefined, { idleTimeoutMs: 100 })
      .catch(error => { failure = error; });
    await vi.advanceTimersByTimeAsync(99);
    expect(failure).toBeUndefined();
    await vi.advanceTimersByTimeAsync(1);
    await pending;
    expect(failure).toMatchObject({ name: "TimeoutError", code: "ETIMEDOUT" });
    expect(cancelled).toBe(true);
    expect(fetcher).toHaveBeenCalledTimes(1);
  });
});
