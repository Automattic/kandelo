/**
 * Shared process-lifecycle logic for the Node and browser kernel worker
 * entries.
 *
 * `host/web/src/browser-kernel-worker-entry.ts` and
 * `host/node/src/node-kernel-worker-entry.ts` implement the same fork / vfork /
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
 */
import type { GroupProcessAddressSpace } from "./process-address-space";
import type { ProcessMemorySource } from "./process-memory-views";
import { memoryResolvedStore, type ResolvedStore } from "./vfs/resolved-store";
import type { ImageIntegrity } from "./vfs/image-integrity";

import { type HostDiagnostic, type HostDiagnosticMessage } from "./host-diagnostic";
import type { ProcessMemoryLease } from "./process-memories";
import type { VmInterruptTimerManager } from "./vm-interrupt-timer";
import type { PtyOutputMessage } from "./kernel-protocol-shared";
import type { CentralizedKernelWorker } from "./kernel-worker";
import { retryKernelEntryResult } from "./kernel-entry-retry";
import { MACHINE_REQUEST } from "./machine-request";
import type { LazyFetch } from "./vfs/lazy-download-event";
import { resolveLazyUrl } from "./vfs/lazy-url";
import { resolveImageOwnedLazyAsset } from "./vfs/vfs-asset-group-reference";
import {
  deferredFetches,
  type DeferredProgress,
  type LazyPrepare,
} from "./vfs/deferred-fetch";

/** The backing a single execution image owns. A PID persists across exec. */
export interface ProcessGenerationOwnership {
  memory: WebAssembly.Memory;
  /** Its address space, if a memory group's programs share the memory. */
  space?: GroupProcessAddressSpace;
  memoryLease: ProcessMemoryLease;
}

/** What tells this image from any other of the same process. */
export function addressSpaceOf({ space, memory }: Pick<ProcessGenerationOwnership, "space" | "memory">): ProcessMemorySource {
  return space ?? memory;
}

/**
 * The part of each entry's `ProcessInfo` this module actually reads.
 *
 * Deliberately structural and minimal: each host's richer record satisfies
 * it, and this module cannot reach fields it has no business touching.
 */
export interface ProcessLifecycleInfo extends ProcessGenerationOwnership {
  channelOffset: number;
  ptrWidth: 4 | 8;
}

/** The narrow slice of a host's outbound message union this module posts. */
export type ProcessLifecycleOutboundMessage =
  | HostDiagnosticMessage
  | { type: "response"; requestId: number; result: unknown; error?: string; errno?: number };

/**
 * Everything this module needs from its host. Every genuine platform
 * boundary appears here, so the list of real differences is readable in one
 * place instead of being inferred from two 4,000-line files.
 */
export interface ProcessLifecycleHost<Info extends ProcessLifecycleInfo> {
  /** Send a message to the main thread. */
  post(message: ProcessLifecycleOutboundMessage): void;

  /** Whether `traceVforkMechanism` should emit. Read per call, not cached. */
  isVforkMechanismTraceEnabled(): boolean;

  readonly vmInterruptTimers: VmInterruptTimerManager<Info>;
}

// ── Host-independent helpers ────────────────────────────────────────────────

/** Attach the kernel PTY and start forwarding its output before guest launch. */
export async function prepareProcessPty(
  kernel: CentralizedKernelWorker,
  pid: number,
  { ptyRows, ptyCols }: { ptyRows?: number; ptyCols?: number },
  post: (message: PtyOutputMessage) => void,
): Promise<void> {
  const index = await retryKernelEntryResult(() => kernel.setupPty(pid));
  if (ptyRows != null && ptyCols != null) {
    await kernel.askMachine(MACHINE_REQUEST.resizeTerminal, "", [pid, ptyRows, ptyCols]);
  }
  kernel.onPtyOutput(index, data => post({ type: "pty_output", pid, data }));
}

/**
 * The signal encoded in a shell-style wait status, or null for a plain exit.
 */
export function signalFromExitStatus(exitStatus: number): number | null {
  return exitStatus >= 128 ? (exitStatus - 128) & 0x7f : null;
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

  function respondError(requestId: number, error: string, errno?: number): void {
    host.post({ type: "response", requestId, result: null, error, errno });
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

  return {
    handleVmInterruptTimer,
    reportHostDiagnostic,
    respond,
    respondError,
    traceVforkMechanism,
  };
}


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
    integrity?: ImageIntegrity;
  } | { standaloneVolume: true }),
): void {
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
  const store = options.resolvedStore ?? memoryResolvedStore();
  const { resolution, dispose } = deferredFetches(options.lazyFetcher, () => kernel.rootfsResolutionKernel(), {
    prepare: options.lazyPrepare, address: resolveAddress, onProgress: options.onLazyProgress,
  });
  let disposed = false;
  const close = (): void => {
    if (disposed) return;
    disposed = true;
    dispose();
    // A memory store is this transport's own; a file store's owner closes it.
    if (options.resolvedStore === undefined) void store.close();
  };
  if ("standaloneVolume" in options) {
    kernel.configureRootfsTransport(resolution, store, options.nosuid,
      close);
    return;
  }
  kernel.configureRootfsOverlay(
    resolution,
    store,
    options.nosuid,
    options.imageLength,
    options.imageRead,
    close,
    options.integrity,
  );
}
