/**
 * Shared process-lifecycle logic for the Node and browser kernel worker
 * entries.
 *
 * `host/src/browser-kernel-worker-entry.ts` and
 * `host/src/node-kernel-worker-entry.ts` implement the same fork / vfork /
 * clone / exec / spawn / exit / thread lifecycle twice. 105 commits since
 * 2026-06-01 touched an entry file and 73 of them (70%) had to touch both —
 * and the two copies have drifted regardless, in ways ranging from harmless
 * to a VM interrupt timer left armed across a lease release.
 *
 * This module is the single implementation those two entries call. It exists
 * to make the drift structurally impossible, not merely discouraged.
 *
 * ## What belongs here
 *
 * Logic that is the same on every host. The genuine per-host residue is
 * small — constructing a Worker, constructing a `WebAssembly.Memory` and
 * posting a message are already abstracted behind `worker-adapter.ts` and
 * `process-memory.ts` — so "this differs between the hosts" is usually a
 * statement about how the code was written, not about the platform.
 *
 * ## Host differences are declared, not implied
 *
 * Where a real platform boundary exists it is named in
 * `ProcessLifecycleHost`, so a reader can see the whole list. The important
 * one is `terminationProvesQuiescence`:
 *
 * On Node, `await worker.terminate()` is a genuine ownership fence. This is
 * measured, not assumed: a worker parked in `Atomics.wait` on a
 * `SharedArrayBuffer` does not resume once it resolves, while the same
 * `Atomics.notify` wakes a live parked thread. In the browser,
 * `Worker.terminate()` returns `void`, offers no completion signal, and
 * `worker-adapter-browser.ts` has to fabricate the `exit` event itself.
 *
 * That single asymmetry is the real source of three of the four
 * "bug-shaped" divergences the K4 grounding catalogued — thread-slot
 * reclaim, exec-replacement lease release, and the browser-only
 * `memoryRetirementSafe` flag. Declaring it once means the safety model is
 * universal, with Node simply being the host where the predicate always
 * holds, rather than a browser-specific quirk the Node entry appears to be
 * missing.
 */
import { streamLazyResourceBytes, type LazyPrepare } from "./vfs/lazy-fetch-bytes";
import { memoryResolvedStore, type ResolvedStore } from "./vfs/resolved-store";
import { StorageMetadataMap } from "./vfs/storage-memory-budget";
import type { PersistentImageReadBinding } from "./vfs/image-integrity";

import type { ForkExternrefImportWake } from "./fork-externref-import-mailbox";
import type { ForkHostImportOwnerWorker } from "./fork-host-import-runtime";
import type { HostDiagnostic, HostDiagnosticMessage } from "./host-diagnostic";
import type { ProcessMemoryLayout, ProcessMemoryLease } from "./process-memory";
import type { ExactProcessGenerationDetachLedger } from "./process-generation-detach";
import { ThreadPageAllocator, type ThreadTlsRequirements } from "./thread-allocator";
import type {
  VforkExactCompletionReason,
  VforkLifetimeCoordinator,
} from "./vfork-lifetime";
import type { VmInterruptTimerManager } from "./vm-interrupt-timer";
import { WASM_PAGE_SIZE } from "./constants";
import type { PtyOutputMessage } from "./kernel-protocol-shared";
import type { CentralizedKernelWorker } from "./kernel-worker";
import { retryKernelEntryResult } from "./kernel-entry-retry";
import type { LazyFetch } from "./vfs/lazy-download-event";
import { resolveLazyUrl } from "./vfs/lazy-url";
import { resolveImageOwnedLazyAsset } from "./vfs/vfs-asset-group-reference";
import {
  buildRootfsResolution,
  waitForDeferredFetch,
  type DeferredProgress,
  type ResolveBytes,
} from "./vfs/rootfs-lazy-archives";

/** Bytes one pthread slot (TLS, stack and channel pages) occupies. */

/** The backing a single execution image owns. A PID persists across exec. */
export interface ProcessGenerationOwnership {
  memory: WebAssembly.Memory;
  memoryLease: ProcessMemoryLease;
}

/** A parent's control slot, borrowed until exact vfork exec/exit teardown. */
export interface VforkWorkspaceOwnership {
  readonly allocator: ThreadPageAllocator;
  readonly slotStartPage: number;
  released: boolean;
}

/**
 * The part of each entry's `ProcessInfo` this module actually reads.
 *
 * Deliberately structural and minimal: each host's richer record satisfies
 * it, and this module cannot reach fields it has no business touching.
 */
export interface ProcessLifecycleInfo extends ProcessGenerationOwnership {
  channelOffset: number;
  vforkWorkspace?: VforkWorkspaceOwnership;
}

/** The narrow slice of a host's outbound message union this module posts. */
export type ProcessLifecycleOutboundMessage =
  | HostDiagnosticMessage
  | { type: "response"; requestId: number; result: unknown; error?: string };

/**
 * Everything this module needs from its host. Every genuine platform
 * boundary appears here, so the list of real differences is readable in one
 * place instead of being inferred from two 4,000-line files.
 */
export interface ProcessLifecycleHost<Info extends ProcessLifecycleInfo> {
  /** Send a message to the main thread. */
  post(message: ProcessLifecycleOutboundMessage): void;

  /**
   * Whether an awaited worker termination proves the worker has stopped.
   *
   * `true` on Node, where `await worker.terminate()` joins the thread.
   * `false` in the browser, where `Worker.terminate()` reports nothing and a
   * guest parked in `Atomics.wait` cannot be observed to have stopped. When
   * this is `false`, a slot or a memory backing released after termination
   * must be force-retired rather than exactly released.
   *
   * NOT YET CONSUMED. Both hosts declare it correctly, but the code that
   * should branch on it — thread-slot reclaim in `handleClone`, the exec
   * rollback's lease release, and the browser's `memoryRetirementSafe`
   * bookkeeping — still lives in the two entries and has not been moved here.
   * It is declared now because it is the adjudicated form of that behaviour
   * and the next tranche derives all three from it; until then it documents
   * the boundary rather than enforcing it.
   */
  readonly terminationProvesQuiescence: boolean;

  /** Whether `traceVforkMechanism` should emit. Read per call, not cached. */
  isVforkMechanismTraceEnabled(): boolean;

  readonly vforkLifetimes: VforkLifetimeCoordinator<Info>;
  readonly vmInterruptTimers: VmInterruptTimerManager<Info>;

  /** Reserve a host-owned region for one thread slot, returning its page. */
  reserveThreadSlotStartPage(pid: number, bytes: number): number;

  /** Owner registry for the fork host-import protocol, keyed by worker. */
  readonly forkHostImportsByWorker: WeakMap<object, ForkHostImportOwnerWorker>;
}

// ── Host-independent helpers ────────────────────────────────────────────────

/** Attach the kernel PTY and start forwarding its output before guest launch. */
export async function prepareProcessPty(
  kernel: CentralizedKernelWorker,
  pid: number,
  { ptyRows, ptyCols }: { ptyRows?: number; ptyCols?: number },
  post: (message: PtyOutputMessage) => void,
): Promise<number> {
  const index = await retryKernelEntryResult(() => kernel.setupPty(pid));
  if (ptyRows != null && ptyCols != null) {
    kernel.ptySetWinsize(index, ptyRows, ptyCols);
  }
  kernel.onPtyOutput(index, data => post({ type: "pty_output", pid, data }));
  return index;
}

/**
 * Retire exec's discarded image through the same owner as exit and terminate.
 * Call only after the kernel accepted the replacement registration and exec
 * finished the old worker/channel retirement. The old image is superseded;
 * this operation must never remove or reap the replacement's persistent PID.
 */
export async function retireSupersededExecGeneration<T extends ProcessGenerationOwnership>(
  ledger: ExactProcessGenerationDetachLedger<T>,
  pid: number,
  generation: T,
  quiescent: boolean,
): Promise<void> {
  const result = await ledger.detach({
    pid,
    generation,
    memory: generation.memory,
    // The caller's successful replacement registration already proved this.
    // Exec owns the old channel cleanup; repeating a kernel detach here could
    // delay launching the replacement without adding an ownership proof.
    detach: () => false,
    settle: () => {},
    retire: commit => {
      if (quiescent) generation.memoryLease.release();
      else generation.memoryLease.releaseAfterForcedTermination();
      commit(quiescent ? "quiescent" : "forced");
    },
  });
  if (result.status !== "released") throw result.error;
  if ("postCommitError" in result) throw result.postCommitError;
}

/**
 * The signal encoded in a shell-style wait status, or null for a plain exit.
 */
export function signalFromExitStatus(exitStatus: number): number | null {
  return exitStatus >= 128 ? (exitStatus - 128) & 0x7f : null;
}

/**
 * Whether an error means "that path is not there", as opposed to a real
 * failure that should abort exec resolution.
 */
export function isMissingPathError(err: unknown): boolean {
  if (!err || typeof err !== "object") return false;
  const errno = rootfsErrno(err);
  if (errno === ROOTFS_ENOENT_ERRNO || errno === ROOTFS_ENOTDIR_ERRNO) return true;
  const code = (err as { code?: unknown }).code;
  if (code === -2 || code === "ENOENT") return true;
  // The kernel owns `/`, so the host mount table holds only the host-backed
  // mounts beneath it. A path none of them covers reaches `VirtualPlatformIO`
  // with no mount ("ENOENT: no mount for path: ..."), which is a missing path,
  // not a hard failure.
  const message = (err as { message?: unknown }).message;
  return typeof message === "string" &&
    message.startsWith("ENOENT: no mount for path");
}

// ── Host-parameterised lifecycle ────────────────────────────────────────────

/**
 * Bind the shared lifecycle logic to one host.
 *
 * Returns plain functions rather than a class so each entry can destructure
 * exactly what it uses and the call sites read the same as before.
 */
export function createProcessLifecycle<Info extends ProcessLifecycleInfo>(
  host: ProcessLifecycleHost<Info>,
) {
  function traceVforkMechanism(event: string, fields: string): void {
    if (!host.isVforkMechanismTraceEnabled()) return;
    console.log(`[vfork-mechanism] event=${event} ${fields}`);
  }

  function reportHostDiagnostic(
    diagnostic: HostDiagnostic,
    level: "error" | "warn" = "error",
  ): void {
    if (level === "warn") console.warn(diagnostic.message);
    else console.error(diagnostic.message);
    host.post({ type: "host_diagnostic", ...diagnostic });
  }

  function respond(requestId: number, result: unknown): void {
    host.post({ type: "response", requestId, result });
  }

  function respondError(requestId: number, error: string): void {
    host.post({ type: "response", requestId, result: null, error });
  }

  function handleVmInterruptTimer(
    msg: {
      pid: number;
      timedOutPtr: number;
      vmInterruptPtr: number;
      seconds: number;
    },
    pid: number,
    process: Info,
  ): void {
    if (msg.pid !== pid) return;
    host.vmInterruptTimers.handleRequest(pid, process, msg);
  }

  /** Return a borrowed vfork control slot to its owning allocator, once. */
  function releaseVforkWorkspace(info: Info): void {
    const workspace = info.vforkWorkspace;
    if (!workspace || workspace.released) return;
    workspace.released = true;
    workspace.allocator.free(workspace.slotStartPage);
  }

  /**
   * Close out a vfork child's generation.
   *
   * `exact` says whether the caller holds a real quiescence fence for the
   * child. Without one the address space must stay contained rather than be
   * handed back, because the borrowed backing is the *parent's*.
   */
  function completeVforkGenerationTeardown(
    info: Info,
    exact: boolean,
    reason: VforkExactCompletionReason,
    cause?: unknown,
  ): void {
    const phase = host.vforkLifetimes.phaseForChild(info);
    if (phase === undefined) return;
    if (!exact) {
      host.vforkLifetimes.requireAddressSpaceContainment(
        info,
        cause ?? new Error("vfork child teardown lacked an exact quiescence fence"),
      );
      return;
    }
    traceVforkMechanism(
      "exact_teardown",
      `child_channel=${info.channelOffset} reason=${reason}`,
    );
    releaseVforkWorkspace(info);
    if (phase === "starting") {
      host.vforkLifetimes.completeWithoutBorrow(
        info,
        reason === "exit" ? "exit" : "signal",
      );
    } else {
      host.vforkLifetimes.completeAfterExactTeardown(info, reason);
    }
  }

  function threadAllocatorForLayout(
    layout: ProcessMemoryLayout,
    ptrWidth: 4 | 8,
    pid: number,
    tlsRequirements: ThreadTlsRequirements,
  ): ThreadPageAllocator {
    return new ThreadPageAllocator({
      firstSlotStartPage: layout.firstThreadSlotPage,
      maxPageExclusive: layout.threadArenaEndPage,
      ptrWidth,
      reservedSlots: layout.threadSlotCount,
      tlsRequirements,
      reserveSlotStartPage: (byteLength) =>
        host.reserveThreadSlotStartPage(pid, byteLength) / WASM_PAGE_SIZE,
    });
  }

  function bindForkHostImports(
    worker: object,
    owner: ForkHostImportOwnerWorker,
  ): void {
    host.forkHostImportsByWorker.set(worker, owner);
  }

  function dispatchForkHostImport(
    worker: object,
    message: { wake: ForkExternrefImportWake },
  ): void {
    const owner = host.forkHostImportsByWorker.get(worker);
    if (!owner || !owner.dispatch(message.wake)) {
      reportHostDiagnostic({
        pid: message.wake.pid,
        source: "fork host-import protocol",
        message:
          `[kernel-worker] ignored stale or unbound fork host-import wake `
          + `pid=${message.wake.pid} sender=${message.wake.senderId}`,
      }, "warn");
    }
  }

  return {
    bindForkHostImports,
    completeVforkGenerationTeardown,
    dispatchForkHostImport,
    handleVmInterruptTimer,
    releaseVforkWorkspace,
    reportHostDiagnostic,
    respond,
    respondError,
    threadAllocatorForLayout,
    traceVforkMechanism,
  };
}

export type ProcessLifecycle<Info extends ProcessLifecycleInfo> =
  ReturnType<typeof createProcessLifecycle<Info>>;


// ── Kernel-owned root filesystem ────────────────────────────────────────────
//
// The kernel owns `/` and the scratch mounts. What a worker entry still does
// for them is the same on both hosts: hand the kernel the boot image and a
// byte pipe for what the image does not carry, and read or write `/` files on
// the main thread's behalf through the kernel. These helpers are that common
// part; where the two entries differ is only in where the image bytes and the
// lazy transport come from, and those are the parameters.

/**
 * Hand the boot image's `/` tree to the in-kernel rootfs.
 *
 * Installs the deferred-resource provider the kernel uses for files the image
 * names but does not carry (URL-backed lazy files and lazy archives), and the
 * image byte window the kernel reads image-backed file content through. The
 * kernel parses the image itself; the host supplies bytes, not a tree.
 *
 * `lazyUrlMap` maps an address the image records to the URL this deployment
 * serves it at, `lazyAssetDirectory` resolves any address in the image-owned
 * grammar to its package member under that directory, and `lazyUrlBase`
 * resolves any other relative address against the deployment, as the TypeScript filesystem's URL rewriting did before the
 * kernel owned `/`. The image is not rewritten: the address is resolved at
 * fetch time, so a closed-asset fetcher keyed by resolved URLs still finds its
 * bytes.
 */
export function configureRootfsOverlayFromImage(
  kernel: CentralizedKernelWorker,
  options: {
    /** Report lazy transfer progress. The fetch is the host's, so its progress is too. */
    onLazyProgress?: DeferredProgress;
    foreignPrefixes: string[];
    nosuid: boolean;
    lazyFetcher?: LazyFetch;
    /** Local work before `lazyFetcher` can fetch an address; see `LazyPrepare`. */
    lazyPrepare?: LazyPrepare;
    /** Scratch storage for resolved deferred bytes: an OPFS or session-directory
     *  file. Without one, resolved bytes are kept in this worker's memory. */
    resolvedStore?: ResolvedStore;
    lazyUrlBase?: string;
    /** Where the deployment serves an address the image records; consulted
     *  before `lazyUrlBase`. See `lazyUrlMap` in `browser-kernel-protocol.ts`. */
    lazyUrlMap?: Readonly<Record<string, string>>;
    /** Where the deployment serves package members; consulted after
     *  `lazyUrlMap`. See `lazyAssetDirectory` in `browser-kernel-protocol.ts`. */
    lazyAssetDirectory?: string;
  } & ({
    /** Read the image at a CONTAINER offset; `0` at or past the end. */
    imageRead: (at: number, dest: Uint8Array) => number;
    imageLength: number;
    persistentImageBinding?: PersistentImageReadBinding;
  } | { standaloneVolume: true }),
): (standalone?: boolean) => Map<string, number> {
  let declaredSizes = "standaloneVolume" in options;
  let resourceLimits: Map<string, number> | undefined;
  const metadataBudget = kernel.rootfsTransportMetadataBudget();
  const installedLazyFetcher = options.lazyFetcher;
  const installedLazyPrepare = options.lazyPrepare;
  const onLazyProgress = options.onLazyProgress;
  const lazyUrlBase = options.lazyUrlBase;
  const lazyUrlMap = options.lazyUrlMap;
  const lazyAssetDirectory = options.lazyAssetDirectory;
  const resolveAddress = (url: string): string => {
    if (
      lazyUrlMap !== undefined
      && Object.prototype.hasOwnProperty.call(lazyUrlMap, url)
    ) {
      return lazyUrlMap[url]!;
    }
    const member = lazyAssetDirectory === undefined
      ? null
      : resolveImageOwnedLazyAsset(lazyAssetDirectory, url);
    if (member !== null) return member;
    return lazyUrlBase ? resolveLazyUrl(lazyUrlBase, url) : url;
  };
  kernel.setRootfsExportLazyResolver(uri => {
    if (!uri) throw new Error("The lazy resource has no address");
    return new URL(resolveAddress(uri), globalThis.location?.href);
  });
  // Resolve an address the image records: map it to where this deployment
  // serves it and stream it to the kernel, which owns the bytes from there.
  const resolveBytes: ResolveBytes = async (url, size, reload, sink, onProgress, signal) => {
    if (installedLazyFetcher === undefined) {
      // With no transport installed a lazy read genuinely cannot succeed;
      // the kernel reports EIO to the guest rather than hanging.
      throw new Error("no lazy transport configured");
    }
    const resolved = resolveAddress(url);
    const limit = declaredSizes ? size : resourceLimits?.get(url);
    if (limit === undefined) throw new Error(`No native lazy resource bound for ${url}`);
    const prepare: LazyPrepare | undefined = installedLazyPrepare === undefined
      ? undefined
      : (_address, prepareSignal) => installedLazyPrepare(resolved, prepareSignal);
    return streamLazyResourceBytes(
      (_address, init) => installedLazyFetcher(resolved, reload ? { ...init, cache: "reload" } : init),
      url, limit, sink, onProgress, { prepare, signal },
    );
  };
  const store = options.resolvedStore ?? memoryResolvedStore();
  const { resolution, whenSettles, dispose } = buildRootfsResolution(
    resolveBytes,
    () => kernel.rootfsResolutionKernel(),
    onLazyProgress === undefined
      ? undefined
      : (event) => onLazyProgress({
          ...event,
          url: resolveAddress(event.url),
        }),
    metadataBudget,
  );
  let disposed = false;
  const close = (): void => {
    if (disposed) return;
    disposed = true;
    dispose();
    // A memory store is this transport's own; a file store's owner closes it.
    if (options.resolvedStore === undefined) void store.close();
    if (resourceLimits instanceof StorageMetadataMap) resourceLimits.dispose();
    else resourceLimits?.clear();
    resourceLimits = undefined;
  };
  if ("standaloneVolume" in options) {
    kernel.configureRootfsTransport(resolution, store, options.foreignPrefixes, options.nosuid,
      whenSettles, close);
    // Node can resolve new repository URLs lazily. There is no URL census on a volume boot.
    return () => new Map<string, number>();
  }
  kernel.configureRootfsOverlay(
    resolution,
    store,
    options.foreignPrefixes,
    options.nosuid,
    options.imageLength,
    options.imageRead,
    whenSettles,
    close,
    options.persistentImageBinding,
  );
  // Populate only after native image validation, outside Wasm imports. These
  // are transfer bounds, never a second filesystem or content authority.
  return (standalone = false) => {
    if (disposed) throw new Error("Root filesystem deferred transport is disposed");
    if (standalone) {
      declaredSizes = true;
      if (resourceLimits instanceof StorageMetadataMap) resourceLimits.dispose();
      resourceLimits = undefined;
      return new Map<string, number>();
    }
    const next = kernel.rootfsLazyResourceLimits(metadataBudget);
    if (resourceLimits instanceof StorageMetadataMap) resourceLimits.dispose();
    resourceLimits = next;
    return next;
  };
}

const ROOTFS_EAGAIN_ERRNO = 11;
const ROOTFS_ENOENT_ERRNO = 2;
const ROOTFS_ENOTDIR_ERRNO = 20;
const ROOTFS_EISDIR_ERRNO = 21;
const ROOTFS_ETIMEDOUT_ERRNO = 110;
/**
 * A lazy file under `/` whose bytes have not arrived reads as EAGAIN; the
 * fetch runs on this worker's event loop, so a retry waits for it to settle
 * (`waitForDeferredFetch`) rather than spinning on microtasks. Only an EAGAIN
 * with no fetch in flight — which this pipe does not produce — falls back to
 * this plain timer between retries. Matches `readPreparedExecTarget` in
 * `host/src/exec-target.ts`.
 */
const ROOTFS_RETRY_DELAY_MS = 10;
/**
 * Budget for EAGAIN while no deferred fetch is in flight, which this pipe does
 * not produce. It counts only that time: a fetch in flight is bounded by the
 * transport's own preparation and idle deadlines (`withLazyResponse` in
 * `vfs/lazy-fetch-bytes.ts`), so a second clock here could only misjudge a
 * slow but healthy fetch as stuck.
 */
const ROOTFS_RETRY_MAX_WAIT_MS = 30_000;

/** A `/` read that spent {@link ROOTFS_RETRY_MAX_WAIT_MS} retrying EAGAIN with no fetch in flight. */
export class RootfsReadTimeoutError extends Error {
  readonly errno = ROOTFS_ETIMEDOUT_ERRNO;
  constructor(path: string, waitedMs: number) {
    super(
      `rootfs read of ${path} timed out after ${waitedMs}ms of EAGAIN ` +
        "with no lazy file fetch in flight",
    );
    this.name = "RootfsReadTimeoutError";
  }
}

function rootfsErrno(error: unknown): number | undefined {
  const errno = (error as { errno?: unknown }).errno;
  return typeof errno === "number" ? errno : undefined;
}

/**
 * Read a `/` file through the kernel, for a host-side caller that needs the
 * bytes (the spawn preflight resolving what a launch would run).
 *
 * ENOENT/ENOTDIR/EISDIR mean "not a readable regular file here" and return
 * null so the caller can fall through to its other sources. A lazy file whose
 * bytes are still arriving is retried until they land; any other errno is a
 * real failure and is thrown.
 *
 * `rootfsReadFile` is an immediate kernel entry. A caller running inside a
 * protocol transaction (the SYS_SPAWN preflight) can find the entry gate busy;
 * `retryKernelEntryResult` retries that on a later host turn, which is safe
 * because the gate rejects the read before touching kernel state.
 */
export function readRootfsFileWithRetry(
  kernel: CentralizedKernelWorker,
  path: string,
): Promise<Uint8Array | null> {
  return readKernelFileWithRetry(kernel, path, () => kernel.rootfsReadFile(path));
}

/** Worker inspection follows the entire live namespace, including mounts. */
export function readNamespaceFileWithRetry(
  kernel: CentralizedKernelWorker,
  path: string,
): Promise<Uint8Array | null> {
  return readKernelFileWithRetry(kernel, path, () => kernel.rootfsInspectFile(path));
}

export function readNamespaceFileRangeWithRetry(
  kernel: CentralizedKernelWorker,
  path: string,
  offset: number,
  length: number,
): Promise<Uint8Array | null> {
  return readKernelFileWithRetry(kernel, path, () => kernel.rootfsInspectFileRange(path, offset, length));
}

async function readKernelFileWithRetry(
  kernel: CentralizedKernelWorker,
  path: string,
  read: () => Uint8Array,
): Promise<Uint8Array | null> {
  let idleWaitedMs = 0;
  for (;;) {
    try {
      return await retryKernelEntryResult(read);
    } catch (error) {
      const errno = rootfsErrno(error);
      if (
        errno === ROOTFS_ENOENT_ERRNO ||
        errno === ROOTFS_ENOTDIR_ERRNO ||
        errno === ROOTFS_EISDIR_ERRNO
      ) {
        return null;
      }
      if (errno !== ROOTFS_EAGAIN_ERRNO) throw error;
      const inFlight = kernel.deferredFetchSettled();
      if (inFlight !== null) {
        // WHY not a fixed timer: the bytes usually land well inside one timer
        // period, and every first read of a lazy file (the spawn preflight of
        // a lazy program) paid the rest of that period on top of the fetch.
        // The transport bounds the fetch, so this wait needs no deadline.
        await inFlight;
        continue;
      }
      if (idleWaitedMs >= ROOTFS_RETRY_MAX_WAIT_MS) {
        throw new RootfsReadTimeoutError(path, idleWaitedMs);
      }
      const started = performance.now();
      await waitForDeferredFetch(null, ROOTFS_RETRY_DELAY_MS);
      idleWaitedMs += performance.now() - started;
    }
  }
}

/**
 * Whether a kernel rootfs read failure means "no readable regular file at
 * that path" rather than a real error, for the main thread's `read_vfs_file`.
 */
export function isRootfsMissingFileError(error: unknown): boolean {
  const errno = rootfsErrno(error);
  return errno === ROOTFS_ENOENT_ERRNO ||
    errno === ROOTFS_ENOTDIR_ERRNO ||
    errno === ROOTFS_EISDIR_ERRNO;
}
