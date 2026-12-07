import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { openNodeDeferredByteStorage } from "../src/vfs/node-deferred-byte-storage";
import { openOpfsDeferredByteStorage } from "../src/vfs/opfs-deferred-byte-storage";
import { MAX_RESOLVED_STORE_IO_BYTES } from "../src/vfs/resolved-store";
import { streamLazyResourceBytes, type LazyTransferOptions } from "../src/vfs/lazy-fetch-bytes";
import {
  buildRootfsResolution,
  type DeferredFetchSettled,
  type ResolutionKernel,
  type ResolutionSink,
  type RootfsResolution,
} from "../src/vfs/rootfs-lazy-archives";
import { StorageMemoryBudget } from "../src/vfs/storage-memory-budget";
import { configureRootfsOverlayFromImage, readNamespaceFileRangeWithRetry, readRootfsFileWithRetry } from "../src/process-lifecycle";
import { readPreparedExecTarget } from "../src/exec-target";

/**
 * The host transport behind deferred-resource resolution: transfer deadlines,
 * streaming into the kernel, address mapping, the read-retry backstops, and
 * the OPFS scratch store's ownership. Storage layout and checking are the
 * kernel's (`runtime-core::resolved`).
 */

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

const discard: ResolutionSink = { reset() {}, write() {} };

function stream(response: () => Promise<Response>, maxBytes: number, options: LazyTransferOptions, onProgress?: () => void) {
  return streamLazyResourceBytes(response, "resource", maxBytes, discard, onProgress, options);
}

/** A native kernel stand-in with just enough of a resolver to answer reads:
 * the first read starts a resolution, and the bytes become readable when it
 * ends. */
function fakeNativeKernel(limits: Map<string, number>) {
  let resolution!: RootfsResolution;
  let settled!: DeferredFetchSettled;
  const resources = new Map<string, { bytes: number[]; state: "resolving" | "ready" | "failed" }>();
  const requests = new Map<number, string>();
  let next = 1;
  const resolutionKernel: ResolutionKernel = {
    resolveData: (request, bytes) => { resources.get(requests.get(request)!)!.bytes.push(...bytes); return 0; },
    resolveRestart: (request) => { resources.get(requests.get(request)!)!.bytes = []; return 0; },
    resolveEnd: (request, status) => {
      resources.get(requests.get(request)!)!.state = status === 0 ? "ready" : "failed";
      return 2;
    },
    backgroundStep: () => 0,
    schedule: (work) => { setTimeout(work, 0); },
  };
  const native = {
    configureRootfsOverlay: (
      value: RootfsResolution, _store: unknown, _prefixes: string[], _nosuid: boolean,
      _length: number, _read: unknown, wait: DeferredFetchSettled,
    ) => { resolution = value; settled = wait; },
    setRootfsExportLazyResolver: () => {},
    rootfsLazyResourceLimits: () => limits,
    rootfsTransportMetadataBudget: () => new StorageMemoryBudget(),
    rootfsResolutionKernel: () => resolutionKernel,
  } as unknown as Parameters<typeof configureRootfsOverlayFromImage>[0];
  const read = (uri: string, destination: Uint8Array): number => {
    const resource = resources.get(uri);
    if (resource === undefined) {
      const request = next++;
      resources.set(uri, { bytes: [], state: "resolving" });
      requests.set(request, uri);
      const started = resolution.resolve(request, uri, limits.get(uri)!, false);
      return started < 0 ? started : -11;
    }
    if (resource.state === "resolving") return -11;
    if (resource.state === "failed") return -5;
    const count = Math.min(destination.byteLength, resource.bytes.length);
    destination.set(resource.bytes.slice(0, count));
    return count;
  };
  return { native, read, settled: () => settled() };
}

describe("deferred resolution transport", () => {
  it.each(["body", "HTTP error cleanup"])("times out a stalled %s even when stream cancellation never settles", async kind => {
    vi.useFakeTimers();
    let begin!: () => void;
    const started = new Promise<void>(resolve => { begin = resolve; });
    const cancel = vi.fn(() => new Promise<void>(() => {}));
    let failure: unknown;
    const stalled = stream(async () => new Response(new ReadableStream({
      pull() { begin(); },
      cancel,
    }), { status: kind === "body" ? 200 : 503 }), 1, { idleTimeoutMs: 100 }).catch(error => { failure = error; });
    await started;
    await vi.advanceTimersByTimeAsync(100);
    expect(failure).toMatchObject({ name: "TimeoutError", code: "ETIMEDOUT" });
    await stalled;
    expect(cancel).toHaveBeenCalledTimes(1);
  });

  it("renews the inactivity deadline only for received bytes, not total transfer duration", async () => {
    vi.useFakeTimers();
    let controller!: ReadableStreamDefaultController<Uint8Array>;
    let begin!: () => void;
    const started = new Promise<void>(resolve => { begin = resolve; });
    let progressed: (() => void) | undefined;
    const result = stream(async () => new Response(new ReadableStream({
      start(value) { controller = value; begin(); },
    })), 4, { idleTimeoutMs: 100 }, () => progressed?.());
    await started;
    for (const value of [1, 2, 3, 4]) {
      const observed = new Promise<void>(resolve => { progressed = resolve; });
      controller.enqueue(new Uint8Array([value]));
      await observed;
      await vi.advanceTimersByTimeAsync(80);
    }
    controller.close();
    expect(await result).toBe(4);
    expect(vi.getTimerCount()).toBe(0);
  });

  it.each(["interval", "eager"])("does not let %s empty chunks keep a dead transfer alive", async kind => {
    vi.useFakeTimers();
    let begin!: () => void;
    const started = new Promise<void>(resolve => { begin = resolve; });
    let timer: ReturnType<typeof setInterval> | undefined;
    let failure: unknown;
    const stalled = stream(async () => new Response(new ReadableStream({
      start(controller) {
        if (kind === "interval") timer = setInterval(() => controller.enqueue(new Uint8Array()), 10);
        begin();
      },
      pull(controller) { if (kind === "eager") controller.enqueue(new Uint8Array()); },
      cancel() { clearInterval(timer); },
    })), 1, { idleTimeoutMs: 100 }).catch(error => { failure = error; });
    try {
      await started;
      await vi.advanceTimersByTimeAsync(100);
      expect(failure).toMatchObject({ name: "TimeoutError", code: "ETIMEDOUT" });
      await stalled;
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      clearInterval(timer!);
    }
  });

  it("streams a 96 MiB resolution into the kernel in store-sized pieces without a whole-resource read", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-resolved-store-test-"));
    const store = openNodeDeferredByteStorage(directory);
    let pieces = 0;
    let largest = 0;
    let written = 0;
    let ended!: (status: number) => void;
    const done = new Promise<number>((resolve) => { ended = resolve; });
    const kernel: ResolutionKernel = {
      resolveData: (_request, bytes) => {
        pieces++;
        largest = Math.max(largest, bytes.byteLength);
        written += store.writeAt(written, bytes);
        return 0;
      },
      resolveRestart: () => 0,
      resolveEnd: (_request, status) => { ended(status); return 0; },
      backgroundStep: () => 0,
      schedule: (work) => work(),
    };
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
    const arrayBuffer = vi.spyOn(response, "arrayBuffer").mockRejectedValue(new Error("whole resource read"));
    try {
      const { resolution } = buildRootfsResolution((uri, limit, _reload, sink, progress, signal) =>
        streamLazyResourceBytes(async () => response, uri, limit, sink, progress, { signal }), () => kernel);
      expect(resolution.resolve(1, "large", size, false)).toBe(0);
      expect(await done).toBe(0);
      expect(arrayBuffer).not.toHaveBeenCalled();
      expect(readdirSync(directory)).toEqual([]);
      expect(written).toBe(size);
      expect(pieces).toBe(size / MAX_RESOLVED_STORE_IO_BYTES);
      expect(largest).toBe(MAX_RESOLVED_STORE_IO_BYTES);
      const tail = new Uint8Array(7);
      expect(store.readAt(size - 7, tail)).toBe(7);
      expect(tail.every(byte => byte === 86)).toBe(true);
    } finally {
      store.close();
      rmSync(directory, { recursive: true, force: true });
    }
  });

  it("ends every in-flight resolution in the kernel when the transport closes", async () => {
    // A closing transport aborts its transfers. The kernel must hear that each
    // one ended, or a reader waiting on it keeps getting EAGAIN until its own
    // backstop expires, which outlasts a machine's graceful shutdown.
    const ends: Array<[number, number]> = [];
    const kernel: ResolutionKernel = {
      resolveData: () => 0,
      resolveRestart: () => 0,
      resolveEnd: (request, status) => { ends.push([request, status]); return 0; },
      backgroundStep: () => 0,
      schedule: (work) => work(),
    };
    const { resolution, whenSettles, dispose } = buildRootfsResolution(
      (_uri, _size, _reload, _sink, _progress, signal) => new Promise<number>((_resolve, reject) => {
        signal?.addEventListener("abort", () => reject(signal.reason), { once: true });
      }),
      () => kernel,
    );
    expect(resolution.resolve(1, "stalled", 8, false)).toBe(0);
    expect(resolution.resolve(2, "also-stalled", 8, false)).toBe(0);
    resolution.cancel(2);
    expect(whenSettles()).not.toBeNull();
    dispose();
    await Promise.resolve();
    await Promise.resolve();
    // The kernel cancelled request 2 itself, so only request 1 is ended here.
    expect(ends).toEqual([[1, -5]]);
    expect(whenSettles()).toBeNull();
  });

  it.each(["inspection", "ranged inspection", "prepared exec"])("waits out a long in-flight fetch in a %s read despite wall-clock changes", async kind => {
    vi.useFakeTimers();
    let available = false;
    let finish!: () => void;
    const pending = new Promise<void>(resolve => { finish = resolve; });
    const native = {
      rootfsReadFile: () => {
        if (!available) throw Object.assign(new Error("pending"), { errno: 11 });
        return new Uint8Array([7]);
      },
      rootfsInspectFileRange: vi.fn((_path: string, _offset: number, _length: number) => {
        if (!available) throw Object.assign(new Error("pending"), { errno: 11 });
        return new Uint8Array([7]);
      }),
      execTargetSize: () => 1n,
      execTargetRead: (_owner: number, _target: number, _offset: bigint, destination: Uint8Array) => {
        if (!available) return -11;
        destination[0] = 7;
        return 1;
      },
      execTargetCancel: vi.fn(() => 0),
      // The transport bounds a fetch in flight, so the reader keeps no clock.
      deferredFetchSettled: () => pending,
    };
    let failure: unknown;
    let bytes: Uint8Array | null | undefined;
    const operation = kind === "inspection"
      ? readRootfsFileWithRetry(native as unknown as Parameters<typeof readRootfsFileWithRetry>[0], "/slow")
      : kind === "ranged inspection"
        ? readNamespaceFileRangeWithRetry(native as unknown as Parameters<typeof readNamespaceFileRangeWithRetry>[0], "/slow", 8, 1)
        : readPreparedExecTarget(native, 1, 2);
    const result = operation.then(value => { bytes = value; }, error => { failure = error; });
    await vi.advanceTimersByTimeAsync(20_000);
    vi.setSystemTime(Date.now() + 24 * 60 * 60 * 1000);
    await vi.advanceTimersByTimeAsync(5 * 60_000);
    expect(failure).toBeUndefined();
    available = true;
    finish();
    await result;
    expect(bytes).toEqual(new Uint8Array([7]));
    expect(native.execTargetCancel).not.toHaveBeenCalled();
    if (kind === "ranged inspection") expect(native.rootfsInspectFileRange).toHaveBeenCalledWith("/slow", 8, 1);
    expect(vi.getTimerCount()).toBe(0);
  });

  it.each(["inspection", "ranged inspection", "prepared exec"])("keeps the %s backstop for EAGAIN with no fetch in flight", async kind => {
    vi.useFakeTimers();
    const native = {
      rootfsReadFile: () => { throw Object.assign(new Error("pending"), { errno: 11 }); },
      rootfsInspectFileRange: () => { throw Object.assign(new Error("pending"), { errno: 11 }); },
      execTargetSize: () => 1n,
      execTargetRead: () => -11,
      execTargetCancel: vi.fn(() => 0),
      deferredFetchSettled: () => null,
    };
    let failure: unknown;
    const operation = kind === "inspection"
      ? readRootfsFileWithRetry(native as unknown as Parameters<typeof readRootfsFileWithRetry>[0], "/stuck")
      : kind === "ranged inspection"
        ? readNamespaceFileRangeWithRetry(native as unknown as Parameters<typeof readNamespaceFileRangeWithRetry>[0], "/stuck", 0, 1)
        : readPreparedExecTarget(native, 1, 2);
    const result = operation.catch(error => { failure = error; });
    await vi.advanceTimersByTimeAsync(29_000);
    expect(failure).toBeUndefined();
    await vi.advanceTimersByTimeAsync(1_100);
    expect(failure).toMatchObject({ errno: 110 });
    await result;
    expect(native.execTargetCancel).toHaveBeenCalledTimes(kind === "prepared exec" ? 1 : 0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it.each(["inspection", "prepared exec"] as const)("does not charge slow transport preparation to a %s read", async kind => {
    vi.useFakeTimers();
    const { native, read, settled } = fakeNativeKernel(new Map([["programs/slow.wasm", 3]]));
    // Preparation outlasts the transfer idle timeout, the way repository
    // resolution of a large image does on Node.
    const prepare = vi.fn((_address: string) => new Promise<void>(resolve => setTimeout(resolve, 45_000)));
    const fetcher = vi.fn(async () => new Response(new Uint8Array([4, 5, 6])));
    configureRootfsOverlayFromImage(native, {
      imageRead: () => 0,
      imageLength: 0,
      foreignPrefixes: [],
      nosuid: true,
      lazyFetcher: fetcher,
      lazyPrepare: prepare,
      lazyUrlMap: { "programs/slow.wasm": "repo/programs/slow.wasm" },
    })();
    const readThrough = (destination: Uint8Array): number => read("programs/slow.wasm", destination);
    const kernel = {
      rootfsReadFile: () => {
        const bytes = new Uint8Array(3);
        const count = readThrough(bytes);
        if (count < 0) throw Object.assign(new Error("deferred"), { errno: -count });
        return bytes.subarray(0, count);
      },
      execTargetSize: () => 3n,
      execTargetRead: (_owner: number, _target: number, _offset: bigint, destination: Uint8Array) => readThrough(destination),
      execTargetCancel: vi.fn(() => 0),
      deferredFetchSettled: () => settled(),
    };
    let failure: unknown;
    let bytes: Uint8Array | null | undefined;
    const operation = kind === "inspection"
      ? readRootfsFileWithRetry(kernel as unknown as Parameters<typeof readRootfsFileWithRetry>[0], "/usr/bin/slow")
      : readPreparedExecTarget(kernel, 1, 2);
    const result = operation.then(value => { bytes = value; }, error => { failure = error; });
    await vi.advanceTimersByTimeAsync(44_000);
    expect(failure).toBeUndefined();
    expect(fetcher).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1_000);
    await result;
    expect(failure).toBeUndefined();
    expect(bytes).toEqual(new Uint8Array([4, 5, 6]));
    expect(prepare).toHaveBeenCalledWith("repo/programs/slow.wasm", expect.any(AbortSignal));
    expect(fetcher).toHaveBeenCalledTimes(1);
  });

  it("resolves each native URI separately even when deployment aliases map to the same address", async () => {
    const { native, read, settled } = fakeNativeKernel(new Map([["first", 8], ["second", 8]]));
    let calls = 0;
    const fetcher = vi.fn(async (_url: string, _init?: RequestInit) => new Response(new Uint8Array(8).fill(++calls)));
    configureRootfsOverlayFromImage(native, {
      imageRead: () => 0,
      imageLength: 0,
      foreignPrefixes: [],
      nosuid: true,
      lazyFetcher: fetcher,
      lazyUrlMap: { first: "https://same.invalid/data", second: "https://same.invalid/data" },
    })();
    const target = new Uint8Array(8);
    expect(read("first", target)).toBe(-11);
    await settled();
    expect(read("first", target)).toBe(8);
    expect(target).toEqual(new Uint8Array(8).fill(1));
    expect(read("second", target)).toBe(-11);
    await settled();
    expect(read("second", target)).toBe(8);
    expect(target).toEqual(new Uint8Array(8).fill(2));
    expect(read("first", target)).toBe(8);
    expect(target).toEqual(new Uint8Array(8).fill(1));
    expect(fetcher.mock.calls.every(([url]) => url === "https://same.invalid/data")).toBe(true);
  });
});

describe("OPFS deferred byte storage ownership", () => {
  it("reclaims abandoned stores, preserves live owners and unrelated entries, and bounces shared views", async () => {
    const files = new Map<string, { open: boolean; bytes: Uint8Array }>();
    const abandoned = "spool-11111111-1111-1111-1111-111111111111";
    files.set(abandoned, { open: false, bytes: new Uint8Array() });
    files.set("unrelated", { open: false, bytes: new Uint8Array() });
    let accessFailure: unknown;
    const fileHandle = (name: string) => ({
      kind: "file",
      createSyncAccessHandle: async () => {
        if (accessFailure !== undefined) throw accessFailure;
        const file = files.get(name)!;
        if (file.open) throw new DOMException("busy", "NoModificationAllowedError");
        file.open = true;
        return {
          read: (destination: Uint8Array, { at }: { at: number }) => {
            expect(destination.buffer).not.toBeInstanceOf(SharedArrayBuffer);
            const count = Math.min(destination.byteLength, Math.max(0, file.bytes.byteLength - at));
            destination.set(file.bytes.subarray(at, at + count));
            return count;
          },
          write: (source: Uint8Array, { at }: { at: number }) => {
            expect(source.buffer).not.toBeInstanceOf(SharedArrayBuffer);
            if (file.bytes.byteLength < at + source.byteLength) {
              const larger = new Uint8Array(at + source.byteLength);
              larger.set(file.bytes);
              file.bytes = larger;
            }
            file.bytes.set(source, at);
            return source.byteLength;
          },
          close: () => { file.open = false; },
        };
      },
    });
    const directory = {
      async *entries() { for (const name of files.keys()) yield [name, fileHandle(name)]; },
      getFileHandle: async (name: string) => {
        if (!files.has(name)) files.set(name, { open: false, bytes: new Uint8Array() });
        return fileHandle(name);
      },
      removeEntry: async (name: string) => {
        if (files.get(name)?.open) throw new Error("removed a live store");
        files.delete(name);
      },
    };
    const held = new Set<string>();
    vi.stubGlobal("navigator", {
      locks: {
        request: async (name: string, options: { ifAvailable?: boolean }, callback: (lock: unknown) => unknown) => {
          if (held.has(name) && options.ifAvailable) return callback(null);
          if (held.has(name)) throw new Error("Unexpected concurrent cleanup in unit test");
          held.add(name);
          try { return await callback({ name }); } finally { held.delete(name); }
        },
      },
      storage: { getDirectory: async () => ({ getDirectoryHandle: async () => directory }) },
    });
    const first = await openOpfsDeferredByteStorage();
    expect(files.has(abandoned)).toBe(false);
    const shared = new Uint8Array(new SharedArrayBuffer(4));
    shared.fill(7);
    expect(first.writeAt(0, shared)).toBe(4);
    const second = await openOpfsDeferredByteStorage();
    shared.fill(0);
    expect(first.readAt(0, shared)).toBe(4);
    expect([...shared]).toEqual([7, 7, 7, 7]);
    expect(files.size).toBe(3);
    await first.close();
    await first.close();
    await second.close();
    expect([...files.keys()]).toEqual(["unrelated"]);
    expect(held.size).toBe(0);
    expect(() => first.readAt(0, shared)).toThrow("closed");
    accessFailure = new DOMException("quota", "QuotaExceededError");
    await expect(openOpfsDeferredByteStorage()).rejects.toBe(accessFailure);
    expect([...files.keys()]).toEqual(["unrelated"]);
    expect(held.size).toBe(0);
  });
});
