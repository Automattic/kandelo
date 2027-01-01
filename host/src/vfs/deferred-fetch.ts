/**
 * Fetch the files an image only names.
 *
 * The kernel asks for one try at a time (`host_resolve_resource`) with the
 * address the image recorded. This fetches it by whatever means the host has
 * (a CORS proxy, a closed asset store, a local file, a deployment's hashed
 * paths), hands every byte over, and says how the try ended. Trying again,
 * giving up on a silent source, keeping and checking the bytes, and deciding
 * when they are readable are the kernel's (`runtime-core::resolved`).
 */

import { ERRNO } from "../generated/abi";
import type { LazyDownloadEvent, LazyFetch } from "./lazy-download-event";
import { MAX_RESOLVED_STORE_IO_BYTES } from "./resolved-store";

/** How long the kernel lets {@link LazyPrepare} work: it can compile a resolver. */
const PREPARATION_MS = 10 * 60_000;

/**
 * Local work before an address can be fetched, such as building the file it
 * names. It moves no bytes, so the kernel gives it time of its own.
 */
export type LazyPrepare = (address: string, signal: AbortSignal) => Promise<void>;

export type DeferredProgress = (event: LazyDownloadEvent) => void;

/**
 * The kernel calls a try feeds. Each is one kernel entry, run on a later task
 * of the kernel Worker and in order with the kernel's other ingress; each
 * settles with 0 or a negated errno.
 */
export interface ResolutionKernel {
  /** The next bytes, at most {@link MAX_RESOLVED_STORE_IO_BYTES}; none say that local work is done. */
  resolveData(request: number, bytes: Uint8Array): Promise<number>;
  /** The try ended with 0 or a negated errno. */
  resolveEnd(request: number, status: number, retryAfterMs?: number): Promise<number>;
}

/** What the kernel's `host_resolve_*` imports reach. */
export interface RootfsResolution {
  /** Start one try; the time its local work may take, or a negated errno. */
  resolve(request: number, uri: string, size: number, reload: boolean): number;
  cancel(request: number): void;
  /** The kernel gave up on `uri`, or refused its bytes when `errno` is 0. */
  failed(uri: string, errno: number): void;
}

class HttpFailure extends Error {
  constructor(readonly status: number, readonly retryAfter: string | null) {
    super(`HTTP ${status}`);
  }

  get retryAfterMs(): number | undefined {
    const header = this.retryAfter?.trim();
    if (!header) return undefined;
    const ms = /^\d+$/.test(header) ? Number(header) * 1_000 : Date.parse(header) - Date.now();
    return Number.isNaN(ms) ? undefined : Math.min(Math.max(ms, 0), 0x7fff_ffff);
  }
}

const BROKEN_CONNECTION = new Set([
  "ECONNABORTED", "ECONNREFUSED", "ECONNRESET", "EHOSTUNREACH", "ENETDOWN", "ENETRESET", "ENETUNREACH", "EPIPE",
  "EAI_AGAIN", "UND_ERR_CONNECT_TIMEOUT", "UND_ERR_HEADERS_TIMEOUT", "UND_ERR_SOCKET",
]);

/** An error and what caused it, as far as anybody nests them. */
function* causes(error: unknown): Generator<{ name?: string; code?: string }> {
  for (let depth = 0; typeof error === "object" && error !== null && depth < 8; depth++) {
    yield error;
    error = (error as { cause?: unknown }).cause;
  }
}

/** What a failure of this platform means to the kernel. */
export function fetchErrno(error: unknown): number {
  if (error instanceof HttpFailure) {
    const busy = error.status === 408 || error.status === 429 || error.status >= 500;
    return busy ? ERRNO.EAGAIN : ERRNO.EIO;
  }
  const chain = [...causes(error)];
  const any = (test: (cause: { name?: string; code?: string }) => boolean) => chain.some(test);
  if (any(({ name, code }) => name === "AbortError" || code === "ABORT_ERR")) return ERRNO.EIO;
  if (any(({ name, code }) => name === "QuotaExceededError" || code === "ENOSPC")) return ERRNO.ENOSPC;
  if (any(({ code }) => code === "ENOMEM")) return ERRNO.ENOMEM;
  if (any(({ code }) => code === "EROFS")) return ERRNO.EROFS;
  if (any(({ name, code }) => name === "TimeoutError" || code === "ETIMEDOUT")) return ERRNO.ETIMEDOUT;
  // `fetch` reports every network failure as a TypeError.
  if (any((cause) => cause instanceof TypeError || cause.name === "NetworkError"
    || BROKEN_CONNECTION.has(cause.code!))) return ERRNO.ECONNRESET;
  return ERRNO.EIO;
}

export function deferredFetches(
  fetcher: LazyFetch | undefined,
  kernel: () => ResolutionKernel,
  options: { prepare?: LazyPrepare; address?: (uri: string) => string; onProgress?: DeferredProgress } = {},
): { resolution: RootfsResolution; dispose: () => void } {
  const { prepare, address = (uri: string) => uri } = options;
  const tries = new Map<number, AbortController>();
  /** Why the last try of an address failed, until the kernel gives up on it. */
  const reasons = new Map<string, string>();
  let disposed = false;

  const report = (uri: string, event: Pick<LazyDownloadEvent, "status" | "loadedBytes" | "totalBytes" | "error">) => {
    try {
      options.onProgress?.({ ...event, id: uri, kind: "file", url: address(uri), t: Date.now() });
    } catch {
      // Observers do not control the transfer.
    }
  };

  /** Fetch once. Returns the length, or null once the kernel wants no more. */
  const fetchOnce = async (
    request: number, uri: string, size: number, reload: boolean, signal: AbortSignal,
  ): Promise<number | null> => {
    if (fetcher === undefined) throw new Error("no lazy transport configured");
    const hand = async (bytes: Uint8Array) =>
      !signal.aborted && await kernel().resolveData(request, bytes) >= 0 && !signal.aborted;
    const at = address(uri);
    if (prepare !== undefined) {
      try { await prepare(at, signal); }
      catch (cause) { throw Object.assign(new Error(String(cause)), { code: "EIO" }); }
      if (!await hand(new Uint8Array(0))) return null;
    }
    const response = await fetcher(at, reload ? { signal, cache: "reload" } : { signal });
    const reader = response.body?.getReader();
    // Not every fetcher ends its body with the signal.
    signal.addEventListener("abort", () => { void reader?.cancel().catch(() => {}); });
    try {
      if (!response.ok) throw new HttpFailure(response.status, response.headers.get("retry-after"));
      // The size that the image names, for people. The header can count
      // compressed bytes. The kernel refuses more bytes than that.
      const totalBytes = size;
      let loadedBytes = 0;
      let shownPercent = 0;
      for (;;) {
        const next = await reader?.read();
        if (next === undefined || next.done) return loadedBytes;
        // A piece per kernel entry, however large the platform's chunk is.
        for (let offset = 0; offset < next.value.byteLength; offset += MAX_RESOLVED_STORE_IO_BYTES) {
          if (!await hand(next.value.subarray(offset, offset + MAX_RESOLVED_STORE_IO_BYTES))) return null;
        }
        loadedBytes += next.value.byteLength;
        // WHY not each chunk: a platform hands over hundreds a second, and
        // each report is a message to the page, where the terminal's output
        // and the start of sound then wait behind them.
        const percent = Math.floor(loadedBytes * 100 / totalBytes);
        if (percent === shownPercent) continue;
        shownPercent = percent;
        report(uri, { status: "progress", loadedBytes, totalBytes });
      }
    } finally {
      // Stops a body that is not finished. One that never answers holds nothing up.
      void reader?.cancel().catch(() => {});
    }
  };

  const resolve = (request: number, uri: string, size: number, reload: boolean): number => {
    if (disposed || uri === "" || tries.has(request)) return -ERRNO.EIO;
    const controller = new AbortController();
    const { signal } = controller;
    tries.set(request, controller);
    if (!reasons.has(uri)) report(uri, { status: "started", loadedBytes: 0 });
    // The kernel no longer listens to a try it cancelled.
    const end = async (status: number, retryAfterMs?: number) => {
      if (tries.get(request) !== controller) return;
      tries.delete(request);
      await kernel().resolveEnd(request, status, retryAfterMs);
    };
    // WHY a later turn: a fetcher may fail at once, while the kernel is still
    // in the call that asked.
    void Promise.resolve().then(() => fetchOnce(request, uri, size, reload, signal)).then(async (loadedBytes) => {
      if (loadedBytes === null) { tries.delete(request); return; }
      reasons.delete(uri);
      await end(0);
      if (!signal.aborted) report(uri, { status: "complete", loadedBytes });
    }, async (error: unknown) => {
      if (signal.aborted) return;
      reasons.set(uri, error instanceof Error ? error.message : String(error));
      await end(-fetchErrno(error), error instanceof HttpFailure ? error.retryAfterMs : undefined);
    }).catch((error: unknown) => {
      console.error("Deferred fetch could not be ended", error);
    });
    return prepare === undefined ? 0 : PREPARATION_MS;
  };

  const cancel = (request: number): void => {
    const controller = tries.get(request);
    tries.delete(request);
    controller?.abort(new Error("The kernel no longer needs this resource"));
  };

  const failed = (uri: string, errno: number): void => {
    const why = errno === 0
      ? "Native VFS rejected the transfer: size or SHA-256 mismatch"
      : `fetching ${uri} failed: ${reasons.get(uri) ?? `errno ${errno}`}`;
    reasons.delete(uri);
    report(uri, { status: "error", loadedBytes: 0, error: why });
  };

  const dispose = (): void => {
    disposed = true;
    for (const request of [...tries.keys()]) {
      cancel(request);
      // WHY: a reader that waits for these bytes, such as an exec admitted
      // before shutdown, must get its error for the computer to stop.
      void kernel().resolveEnd(request, -ERRNO.EIO).catch(() => {});
    }
  };

  return { resolution: { resolve, cancel, failed }, dispose };
}

/** Serve positioned reads of an image from its bytes. */
export function imageReadFromContainer(container: Uint8Array): (at: number, dest: Uint8Array) => number {
  return (at, dest) => {
    if (!Number.isSafeInteger(at) || at < 0) return -ERRNO.EIO;
    const bytes = container.subarray(at, at + dest.byteLength);
    dest.set(bytes);
    return bytes.byteLength;
  };
}
