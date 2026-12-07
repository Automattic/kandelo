/**
 * The host's remaining job for the kernel-owned `/`: resolve the resources
 * the `/` image does NOT carry into bytes.
 *
 * The kernel owns the `/` tree and reads an image-backed file's content out of
 * the image itself. A deferred file or lazy archive is named by the URI its
 * image recorded; the kernel asks the host to resolve that reference
 * (`host_resolve_resource`), and the host does so by whatever means it has —
 * its fetcher may go through a CORS proxy, a closed asset store, a local file
 * or a deployment's hashed paths. How to resolve an address is the host's
 * business; WHICH address, and everything about the bytes once they exist —
 * where they are kept, whether they match the image, when they are readable —
 * is the kernel's (`runtime-core::resolved`).
 *
 * # One address, no kinds
 *
 * There used to be two kinds of deferred resource here, a URL-backed lazy file
 * addressed by its inode and a lazy archive addressed by an image-assigned
 * archive id, and tables that turned those numbers back into URLs: a second
 * author for where a file's bytes live, with the image as the first. A URI is
 * a complete address, so the host holds no identity of its own: the kernel
 * hands over the address the image recorded and this module resolves it.
 */

import type { LazyDownloadEvent } from "./lazy-download-event";
import type { DeferredByteProgress } from "./lazy-fetch-bytes";
import { StorageMemoryBudget, StorageMetadataMap } from "./storage-memory-budget";
import { MAX_RESOLVED_STORE_IO_BYTES } from "./resolved-store";

const EIO = -5;

const deferredSignals = new WeakMap<Promise<void>, DeferredFetchSignal>();

class DeferredFetchSignal {
  readonly promise: Promise<void>;
  private readonly waiters: StorageMetadataMap<number, () => void>;
  private resolve!: () => void;
  private next = 0;
  private settled = false;

  constructor(budget: StorageMemoryBudget) {
    this.waiters = new StorageMetadataMap(budget);
    try {
      this.promise = new Promise(resolve => { this.resolve = resolve; });
      deferredSignals.set(this.promise, this);
    } catch (error) { this.waiters.dispose(); throw error; }
  }

  waitWithin(maxMs: number): Promise<void> {
    if (this.settled) return Promise.resolve();
    if (!Number.isSafeInteger(this.next)) throw new RangeError("Deferred wait identifiers exhausted");
    const token = this.next++;
    let resolve!: () => void;
    const wait = new Promise<void>(complete => { resolve = complete; });
    let timer: ReturnType<typeof setTimeout> | undefined;
    const finish = () => {
      if (!this.waiters.delete(token)) return;
      clearTimeout(timer);
      resolve();
    };
    this.waiters.set(token, finish);
    try { timer = setTimeout(finish, Math.max(0, maxMs)); }
    catch (error) { this.waiters.delete(token); throw error; }
    return wait;
  }

  complete(): void {
    if (this.settled) return;
    this.settled = true;
    deferredSignals.delete(this.promise);
    for (const finish of this.waiters.values()) finish();
    this.waiters.dispose();
    this.resolve();
  }
}

function deferredErrno(error: unknown): number {
  const failure = error as { name?: string; code?: string } | null;
  if (failure?.name === "QuotaExceededError" || failure?.code === "ENOSPC") return -28;
  if (failure?.code === "ENOMEM") return -12;
  if (failure?.code === "EROFS") return -30;
  if (failure?.name === "TimeoutError" || failure?.code === "ETIMEDOUT") return -110;
  return EIO;
}

// The in-kernel rootfs overlay needs no filesystem from the host: the kernel
// owns materialization and this module only fetches URLs, so nothing here pulls
// bytes THROUGH a filesystem that tracks whether they have arrived.
//
// `RootfsOverlayBaseImage` and `DeferredBody`, which describe what a reader can
// ask an IMAGE about the bodies it does not carry, live in
// `images/vfs/lib/module-base-image.ts`. The runtime asks none of that — the
// kernel names an address and this module fetches it — so the shapes live
// beside the build-time reader that uses them.

/**
 * Serve container-offset reads straight from the container bytes.
 *
 * A caller holding the whole container answers in container coordinates
 * without subtracting anything. OPFS-backed browser boots instead provide a
 * positioned reader directly to the kernel worker.
 */
export function imageReadFromContainer(
  container: Uint8Array,
): (at: number, dest: Uint8Array) => number {
  return (at, dest) => {
    if (!Number.isSafeInteger(at) || at < 0) return EIO;
    if (at >= container.byteLength) return 0; // end of image
    const n = Math.min(dest.byteLength, container.byteLength - at);
    dest.set(container.subarray(at, at + n));
    return n;
  };
}

/**
 * Report transfer progress.
 *
 * Progress belongs to the pipe and not to the kernel, and the distinction is
 * worth stating because it is easy to collapse: how many bytes have ARRIVED is
 * a property of the fetch, which is the host's job. Whether a file is
 * MATERIALIZED is a property of the filesystem, which is the kernel's. Moving
 * status to the kernel does not mean going silent about the transfer.
 */
export type DeferredProgress = (event: LazyDownloadEvent) => void;

function report(
  onProgress: DeferredProgress | undefined,
  event: Omit<LazyDownloadEvent, "t">,
): void {
  if (onProgress === undefined) return;
  try {
    onProgress({ ...event, t: Date.now() });
  } catch {
    // A listener must never break byte resolution.
  }
}

/** The kernel calls a resolution feeds (`kernel_resolve_*`, `kernel_background_step`). */
export interface ResolutionKernel {
  /** The next resolved bytes, at most {@link MAX_RESOLVED_STORE_IO_BYTES}; 0 or a negated errno. */
  resolveData(request: number, bytes: Uint8Array): number;
  /** The resolution restarts from its first byte; 0 or a negated errno. */
  resolveRestart(request: number): number;
  /** The resolution ended (0, or a negated errno); step flags or a negated errno. */
  resolveEnd(request: number, status: number): number;
  /** One bounded step of kernel background work; step flags. */
  backgroundStep(): number;
  /** Run `work` on the kernel Worker's task queue, between other work. */
  schedule(work: () => void): void;
}

/** `kernel_background_step` flags. */
const STEP_MORE = 1;
const STEP_SETTLED = 2;

/** Deliver a resolution's bytes: `reset` restarts it, `write` appends. */
export interface ResolutionSink {
  reset(): void;
  write(bytes: Uint8Array): void;
}

/**
 * Resolve `uri` (at most `size` bytes) into `sink`, by whatever means the host
 * has. `reload` bypasses caches: the kernel refused an earlier result. Resolves
 * with the delivered length, or rejects with the transport failure.
 */
export type ResolveBytes = (
  uri: string,
  size: number,
  reload: boolean,
  sink: ResolutionSink,
  onProgress: DeferredByteProgress,
  signal: AbortSignal,
) => Promise<number>;

/** What the kernel's `host_resolve_*` imports reach. */
export interface RootfsResolution {
  /** Start resolving; 0, or a negated errno when it cannot start. */
  resolve(request: number, uri: string, size: number, reload: boolean): number;
  cancel(request: number): void;
  /** The kernel refused resolved bytes of `uri`: report it to the operator. */
  rejected(uri: string): void;
}

class ResolutionFailure extends Error {
  constructor(readonly errno: number) { super(`kernel refused resolved bytes: errno ${-errno}`); }
}

/**
 * The host half of deferred-resource resolution.
 *
 * The kernel names a resource and asks for it (`host_resolve_resource`); this
 * resolves it through `resolveBytes` and hands every byte to the kernel as it
 * arrives, then reports the outcome. Everything after that is the kernel's
 * (`runtime-core::resolved`): it stores the bytes, checks them against the
 * image in its own bounded background steps, and decides when they become
 * readable. This module runs those steps on the Worker's task queue while the
 * kernel reports more, and signals parked readers when a resource settles.
 * Progress belongs to the transfer, so reporting it stays here.
 */
export function buildRootfsResolution(
  resolveBytes: ResolveBytes,
  kernel: () => ResolutionKernel,
  onProgress?: DeferredProgress,
  metadataBudget = new StorageMemoryBudget(),
): {
  resolution: RootfsResolution;
  /** See {@link DeferredFetchSettled}. */
  whenSettles: DeferredFetchSettled;
  dispose: () => void;
} {
  const transfers = new Map<number, AbortController>();
  let stepping = false;
  let disposed = false;
  let settlement: DeferredFetchSignal | null = null;
  const settle = () => {
    const signal = settlement;
    settlement = null;
    signal?.complete();
  };
  const whenSettles: DeferredFetchSettled = () => {
    if (transfers.size === 0 && !stepping) return null;
    settlement ??= new DeferredFetchSignal(metadataBudget);
    return settlement.promise;
  };
  const step = () => {
    if (disposed) { stepping = false; settle(); return; }
    let flags: number;
    try { flags = kernel().backgroundStep(); } catch (error) {
      stepping = false;
      settle();
      throw error;
    }
    if (flags & STEP_SETTLED) settle();
    if (flags & STEP_MORE) kernel().schedule(step);
    else { stepping = false; settle(); }
  };
  const runSteps = (flags: number) => {
    if (flags & STEP_SETTLED) settle();
    if ((flags & STEP_MORE) && !stepping) {
      stepping = true;
      kernel().schedule(step);
    }
  };

  const resolve = (request: number, uri: string, size: number, reload: boolean): number => {
    if (disposed) return EIO;
    if (uri === "" || !Number.isSafeInteger(size) || size < 0 || transfers.has(request)) return EIO;
    const controller = new AbortController();
    transfers.set(request, controller);
    const base = { id: uri, kind: "file" as const, url: uri };
    report(onProgress, { ...base, status: "started", loadedBytes: 0 });
    const sink: ResolutionSink = {
      reset: () => {
        const result = kernel().resolveRestart(request);
        if (result < 0) throw new ResolutionFailure(result);
      },
      write: (bytes) => {
        for (let at = 0; at < bytes.byteLength; at += MAX_RESOLVED_STORE_IO_BYTES) {
          const result = kernel().resolveData(request, bytes.subarray(at, at + MAX_RESOLVED_STORE_IO_BYTES));
          if (result < 0) throw new ResolutionFailure(result);
        }
      },
    };
    const progress: DeferredByteProgress = (loadedBytes, totalBytes) => {
      if (!controller.signal.aborted) report(onProgress, { ...base, status: "progress", loadedBytes, totalBytes });
    };
    void resolveBytes(uri, size, reload, sink, progress, controller.signal).then((length) => {
      if (controller.signal.aborted) return;
      transfers.delete(request);
      runSteps(kernel().resolveEnd(request, 0));
      report(onProgress, { ...base, status: "complete", loadedBytes: length });
    }, (reason: unknown) => {
      if (controller.signal.aborted) return;
      transfers.delete(request);
      // The kernel already failed a resolution it refused itself.
      const errno = reason instanceof ResolutionFailure ? null : deferredErrno(reason);
      if (errno !== null) runSteps(kernel().resolveEnd(request, errno));
      else settle();
      const detail = reason instanceof Error ? reason.message : String(reason);
      report(onProgress, { ...base, status: "error", loadedBytes: 0, error: `fetching ${uri} failed: ${detail}` });
    }).catch((error: unknown) => {
      console.error("Deferred resolution completion failed", error);
      settle();
    });
    return 0;
  };
  const cancel = (request: number): void => {
    const controller = transfers.get(request);
    transfers.delete(request);
    controller?.abort(new Error("The kernel no longer needs this resource"));
    settle();
  };
  const rejected = (uri: string): void => {
    // WHY: libraries may recover from EIO with missing fonts or data. Native
    // integrity rejection must be visible to the operator, not a successful
    // download followed by silent degradation.
    report(onProgress, { id: uri, kind: "file", url: uri, status: "error", loadedBytes: 0,
      error: "Native VFS rejected the transfer: size or SHA-256 mismatch" });
  };
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    const open = [...transfers];
    transfers.clear();
    for (const [request, controller] of open) {
      controller.abort(new Error("Deferred transport is closing"));
      // WHY: an aborted transfer reports nothing itself, and the kernel would
      // keep answering EAGAIN for it. A reader waiting on it, such as an exec
      // admitted before shutdown, would then hold the machine's graceful
      // teardown until its own backstop expired. Ending it here gives that
      // reader its terminal error, as any other failed transfer does.
      try { kernel().resolveEnd(request, EIO); } catch (error) {
        console.error("Deferred resolution could not be ended at close", error);
      }
    }
    settle();
  };
  return { resolution: { resolve, cancel, rejected }, whenSettles, dispose };
}

/**
 * The next settlement of a deferred fetch in flight, or `null` when nothing is
 * in flight.
 *
 * WHY this exists: a host-side reader that gets `EAGAIN` from a deferred file
 * must wait for the fetch and read again. Waiting on a fixed timer instead
 * charged every first read of a lazy file up to one whole timer period after
 * its bytes had already arrived — on the browser that was ~10 ms added to the
 * first spawn of a lazy program, the cost the kernel-owned `/` introduced over
 * the TypeScript filesystem, which awaited the fetch directly.
 */
export type DeferredFetchSettled = () => Promise<void> | null;

/**
 * Wait until `settled` (a {@link DeferredFetchSettled} result) settles, but no
 * longer than `maxMs`.
 *
 * With nothing in flight there is nothing to wait FOR — an `EAGAIN` then came
 * from somewhere other than this pipe — so the wait is the plain `maxMs`
 * timer, which keeps the caller's retry loop yielding to the event loop
 * rather than spinning on microtasks. With a fetch in flight the timer still
 * bounds the wait, for a caller that polls at a fixed interval. Callers that
 * time out a read should wait on a fetch in flight without a deadline: the
 * transport already bounds it (`withLazyResponse` in `lazy-fetch-bytes.ts`).
 */
export async function waitForDeferredFetch(
  settled: Promise<void> | null,
  maxMs: number,
): Promise<void> {
  const signal = settled === null ? undefined : deferredSignals.get(settled);
  if (signal !== undefined) return signal.waitWithin(maxMs);
  let timer: ReturnType<typeof setTimeout> | undefined;
  const elapsed = new Promise<void>((resolve) => {
    timer = setTimeout(resolve, Math.max(0, maxMs));
  });
  try {
    await (settled === null ? elapsed : Promise.race([settled, elapsed]));
  } finally {
    clearTimeout(timer);
  }
}
