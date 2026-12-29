import { afterEach, describe, expect, it, vi } from "vitest";
import { openOpfsDeferredByteStorage } from "../src/vfs/opfs-deferred-byte-storage";
import type { ResolutionKernel, RootfsResolution } from "../../src/vfs/deferred-fetch";
import { configureRootfsOverlayFromImage } from "../../src/process-lifecycle";
import { awaitContent, type PreparedExecKernel } from "../../src/exec-target";

/**
 * The host's part in reading deferred files: address mapping, waiting for
 * them, the read-retry backstops, and the OPFS scratch store's ownership. Storage layout and checking are the
 * kernel's (`runtime-core::resolved`).
 */

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

/** A native kernel stand-in with just enough of a resolver to answer reads:
 * the first read starts a resolution, and the bytes become readable when it
 * ends, which wakes parked readers as the kernel's settle event does. */
function fakeNativeKernel(limits: Map<string, number>) {
  let resolution!: RootfsResolution;
  let settlement: { promise: Promise<void>; wake: () => void } | null = null;
  const settle = () => { const current = settlement; settlement = null; current?.wake(); };
  const settled = (): Promise<void> | null => {
    if (![...resources.values()].some(({ state }) => state === "resolving")) return null;
    if (settlement === null) {
      let wake!: () => void;
      const promise = new Promise<void>(resolve => { wake = resolve; });
      settlement = { promise, wake };
    }
    return settlement.promise;
  };
  const resources = new Map<string, { bytes: number[]; state: "resolving" | "ready" | "failed" }>();
  const requests = new Map<number, string>();
  let next = 1;
  const resolutionKernel: ResolutionKernel = {
    // Any later turn will do for this stand-in; each call being its own kernel
    // entry on its own task is tested in rootfs-resolution-entry.test.ts. A
    // microtask keeps fake-timer tests from waiting on a timer they never
    // advance.
    resolveData: async (request, bytes) => { resources.get(requests.get(request)!)!.bytes.push(...bytes); return 0; },
    resolveEnd: async (request, status) => {
      resources.get(requests.get(request)!)!.state = status === 0 ? "ready" : "failed";
      settle();
      return 0;
    },
  };
  const native = {
    configureRootfsOverlay: (
      value: RootfsResolution,
    ) => { resolution = value; },
    setRootfsExportLazyResolver: () => {},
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
  return { native, read, settled };
}

/** Look for a program as the kernel does: again whenever the host says that
 * bytes may have arrived. How long it goes on is for the kernel to say. */
async function findProgram(kernel: PreparedExecKernel, attempt: () => number): Promise<number> {
  for (;;) {
    const found = attempt();
    if (found !== -11) return found;
    expect(await awaitContent(kernel)).toEqual({ onTheWay: true });
  }
}

describe("deferred resolution transport", () => {
  it("waits out a long in-flight fetch despite wall-clock changes", async () => {
    vi.useFakeTimers();
    let available = false;
    let finish!: () => void;
    const pending = new Promise<void>(resolve => { finish = resolve; });
    // The kernel bounds a fetch in flight, so the reader keeps no clock.
    const native = { deferredFetchSettled: () => pending };
    let failure: unknown;
    let found: number | undefined;
    const result = findProgram(native as unknown as PreparedExecKernel, () => available ? 31 : -11)
      .then(value => { found = value; }, error => { failure = error; });
    await vi.advanceTimersByTimeAsync(20_000);
    vi.setSystemTime(Date.now() + 24 * 60 * 60 * 1000);
    await vi.advanceTimersByTimeAsync(5 * 60_000);
    expect(failure).toBeUndefined();
    available = true;
    finish();
    await result;
    expect(found).toBe(31);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("does not charge slow transport preparation to a read", async () => {
    vi.useFakeTimers();
    const { native, read, settled } = fakeNativeKernel(new Map([["programs/slow.wasm", 3]]));
    // Preparation outlasts the transfer idle timeout, the way repository
    // resolution of a large image does on Node.
    const prepare = vi.fn((_address: string) => new Promise<void>(resolve => setTimeout(resolve, 45_000)));
    const fetcher = vi.fn(async () => new Response(new Uint8Array([4, 5, 6])));
    configureRootfsOverlayFromImage(native, {
      imageRead: () => 0,
      imageLength: 0,
      nosuid: true,
      lazyFetcher: fetcher,
      lazyPrepare: prepare,
      lazyUrlMap: { "programs/slow.wasm": "repo/programs/slow.wasm" },
    });
    const kernel = { deferredFetchSettled: () => settled() };
    let failure: unknown;
    let found: number | undefined;
    const result = findProgram(kernel as unknown as PreparedExecKernel, () => read("programs/slow.wasm", new Uint8Array(3)))
      .then(value => { found = value; }, error => { failure = error; });
    await vi.advanceTimersByTimeAsync(44_000);
    expect(failure).toBeUndefined();
    expect(fetcher).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1_000);
    await result;
    expect(failure).toBeUndefined();
    expect(found).toBe(3);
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
      nosuid: true,
      lazyFetcher: fetcher,
      lazyUrlMap: { first: "https://same.invalid/data", second: "https://same.invalid/data" },
    });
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
    await expect(openOpfsDeferredByteStorage()).rejects.toMatchObject({
      message: expect.stringMatching(/^Creating deferred byte spool spool-[0-9a-f-]{36} failed: QuotaExceededError: quota$/),
      cause: accessFailure,
    });
    expect([...files.keys()]).toEqual(["unrelated"]);
    expect(held.size).toBe(0);
  });
});
