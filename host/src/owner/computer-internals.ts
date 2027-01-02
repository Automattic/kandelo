/**
 * What is behind `NodeComputer` and `BrowserComputer`, as far as both are
 * alike: the requests to its kernel Worker, and what comes from it. `NodeComputerInternals`
 * and `BrowserComputerInternals` start and end the Worker, and handle what only their
 * platform has. Our own code gets them with `internals()`.
 */
import {
  encodeClipboardText, offerRefusal, readOfferAnswer, selectionRefusal,
  type ClipboardOfferResult, type ClipboardState, type GuestClipboardResult,
} from "./clipboard";
import type { ComputerOptions, SpawnOptions } from "./computer";
import { createDestroyProgressFanout } from "./destroy-progress-fanout";
import { ExchangeController } from "./exchange-controller";
import { ERRNO, FILE_MODES } from "../generated/abi";
import type { HostDiagnostic } from "../shared/host-diagnostic";
import type { InputSource } from "../input/input-source";
import type { KmsDisplayGrid, KmsDisplayReportResult } from "../kernel/instance";
import { awaitGracefulKernelRealmDestroyOutcome, PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS } from "../shared/kernel-realm-destroy";
import type {
  DestroyProgressEvent, HttpRequest, HttpResponse, InitErrorMessage, SharedToOwner, SharedToWorker,
} from "./messages";
import type { GpuDeviceState, KgpuHostStatus } from "../kgpu/kgpu-host";
import type { LinuxService } from "../linux/broker";
import type { LinuxOptions } from "../linux/engine";
import {
  readProcesses, readSyscallCounts, readSyscallTrace,
  type DirectSyscallCount, type ProcessSnapshot, type SyscallTraceEvent,
} from "./process-answers";
import {
  AnswerReader, buffersToTransfer, encodeComputerRequest, halves, isAbsent, isGone, joinPieces, COMPUTER_REQUEST,
  ComputerRequestError, readChanges, readDescription,
  readFileAnswer, readListing,
} from "../shared/request-record";
import type { MemoryGroupLaunch, MemoryGroupComputerOptions } from "../shared/memory-group-launch";
import { validateMemoryGroupUsageList, type MemoryGroupUsage } from "../shared/memory-group-usage";
import {
  embedderConnection, HostTcpServiceEndpoint, parseHostTcpServiceAddress, SharedPorts, validHostTcpServicePort,
  type GuestTcpConnection, type HostTcpConnection, type HostTcpService,
} from "../networking/host-tcp-service";
import type { RemoteSegmentInit, RemoteSegmentPeer } from "../networking/remote-segment-port";
import type { RemoteSessionSnapshot } from "../networking/session-links";
import { createOwnedJobLifetime } from "./owned-job-lifetime";
import type { OwnedJobRead } from "../kernel/owned-jobs";
import { encodeOwnerProgram, withVariables } from "../shared/owner-program";
import { deliverProcessGenerationEvent, type ProcessGenerationEvent } from "../shared/process-generation-observation";
import type { ForkAddressSpaceCopy } from "../program/process-memory";
import type { RuntimeMemoryProfile } from "../shared/runtime-memory-profile";
import type { DiskStorage } from "../vfs/disk-files";
import { assertVfsFileRange } from "../vfs/file-range";
import { isImageIntegrity, type ImageIntegrity } from "../vfs/image-integrity";
import type { LazyDownloadEvent } from "../vfs/lazy-download-event";
import type { OpfsFileReference } from "../vfs/opfs-file-reference";
import type { StagedRootfsImageProgress } from "../vfs/staged-rootfs-image";
import { NoValidOverlayGenerationError, OlderComputerError, UnfinishedDiskError } from "../vfs/saved-computer";
import type { VfsChangeEvent } from "../vfs/types";
import {
  assertVfsWatchPrefix, MAX_VFS_WATCH_PREFIXES, type VfsDirEntrySnapshot, type VfsPathStat,
} from "../vfs/vfs";
import type { WasmModuleCacheStats } from "../kernel/wasm-module-cache";

/** The options that both computers have beside those of `ComputerOptions`. */
export interface InternalOptions {
  /**
   * The computer's memory-group budget: how many bytes all groups together
   * may reserve, and how many groups may exist. The kernel creates groups,
   * sizes them and decides who is a member; the embedder only provisions
   * this total, the way a virtual machine is given its RAM size. Defaults
   * to the selected memory profile's budget.
   */
  memoryGroups?: MemoryGroupComputerOptions;
  /**
   * Every computer has a kgpu display: KMS presents through the GPU
   * worker's presenter. Its frames go to this port, for the display sink at
   * the other end (`attachKgpuDisplaySink`). Without a port, each frame is
   * acknowledged as soon as it is drawn.
   */
  displayPort?: MessagePort;
  /** Worker-owned remote UDP segment; a joiner transfers its native peer port. */
  remoteNetwork?: RemoteSegmentInit;
  /**
   * Kandelo exchange: whether the platform may start the image's agent
   * (`/usr/libexec/kandelo/exchange-agent`) when a batch needs a consumer.
   * `"on-demand"` (the default) or `"off"`, fixed for the computer's
   * lifetime. Embedder code only: never derived from a boot descriptor,
   * shared URL, or image file.
   */
  exchange?: { activation?: "on-demand" | "off" };
  /** Enable the guest-local linux-run service. No Linux instance starts until use. */
  linux?: boolean | LinuxOptions;
  kernelMaxPages?: number;
  rootfsMetadataBytes?: number;
  maxVfsFileReadBytes?: number;
  /**
   * Allocation-admission budget sampled from simultaneously live process
   * address spaces before each new allocation.
   *
   * A running guest can grow its own memory without a JavaScript callback, so
   * aggregate growth may cross this value until the next allocation observes
   * it. The page limit of one process remains the hard per-process growth cap.
   *
   * Retired generations are never reused and pass through a separate short,
   * admission-threshold window before new churn proceeds.
   */
  maxProcessMemoryBytes?: number;
  /**
   * How fork copies a parent's address space (default `"sparse"`).
   * `"sparse"` skips pages that are all zero in the parent, so a large,
   * mostly empty child commits much less memory; fork is somewhat slower.
   * `"dense"` writes every byte: faster fork, more committed memory. Both
   * give the child identical bytes. See `ForkAddressSpaceCopy`.
   */
  forkCopy?: ForkAddressSpaceCopy;
  /**
   * Run eligible syscalls in each process and pthread Worker's own kernel
   * instance (docs/in-thread-kernel.md). Default true; false sends every
   * syscall through the kernel Worker. On Node.js,
   * `KANDELO_DIRECT_SYSCALLS=0` also turns it off.
   */
  directSyscalls?: boolean;
  /** The most processes and threads at once (default: what the browser can run, `mostTasksOf`). */
  mostTasks?: number;
  /** Host default pthread slots when a wasm binary declares -1 (default: 16). */
  defaultThreadSlots?: number;
  /**
   * The kgpu device's state after a reset (Rust GPU slice 6 ruling H9):
   * `restarting` with the delay the kernel chose, `down` when the kernel's
   * restart limit keeps it down until `restartGpu()`, and `up` once a
   * restarted GPU worker serves. The kernel decides; this only reports.
   */
  onGpuDeviceState?: (state: GpuDeviceState) => void;
  /** Whether a clipboard agent shares text with the desktop, and whether the
   * desktop has a copy that the host did not ask for. */
  onClipboardState?: (state: ClipboardState) => void;
  /** Hears all terminals from the start, instead of `onPtyOutput(pid, ...)` for
   * each. */
  onPtyOutput?: (pid: number, data: Uint8Array) => void;
  /** Called as lazy VFS files or archives are fetched on demand. */
  onLazyDownload?: (event: LazyDownloadEvent) => void;
  /**
   * Called when a process is spawned, execs a new program, or exits, so that
   * a view of the processes need not poll. A process that another one started
   * comes with its `ppid`; one that this host started does not.
   */
  onProcessEvent?: (event: { kind: "spawn" | "exec" | "exit"; pid: number; ppid?: number; exitStatus?: number }) => void;
  /** Selected at normal init; install before boot/spawn. Scalar retirement
   * observation only, not native Worker closure or GC. */
  onProcessGenerationEvent?: (event: ProcessGenerationEvent) => void;
}

export interface AllComputerOptions extends ComputerOptions, InternalOptions {}

/** How to run a program, with what only our own code uses. */
export interface InternalSpawnOptions extends SpawnOptions {
  /**
   * Start this root in a memory group: `{ create }` makes a new group for
   * it, `{ name }` joins a live one. The host relays the request with the
   * root's own credentials and the kernel decides. A guest does the same
   * for its own launches with `kandelo-memgroup`. Descendants with a grouped
   * build stay in the group.
   */
  memoryGroup?: MemoryGroupLaunch;
  /** Own this process and its descendants as one cancellable command family. */
  ownedJob?: { id: string; timeoutMs: number };
}

export interface VfsFileSnapshot {
  data: Uint8Array;
  mode: number;
}

/** Where a program finds the certificates that it trusts. In a browser the
 * session's own replace the file. */
const CERTIFICATES = [
  "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt",
  "SSL_CERT_DIR=/etc/ssl/certs",
];

/** A message without the number that `ask` gives it. */
type Unnumbered<Message> = Message extends { requestId: number } ? Omit<Message, "requestId"> : never;

/** Tell each listener. One that fails must not keep the others from hearing. */
function tell<Value>(listeners: Iterable<(value: Value) => void>, value: Value): void {
  for (const listener of listeners) {
    try { listener(value); } catch { /* Its own fault. */ }
  }
}

function startError({ error, recovery }: InitErrorMessage): Error {
  switch (recovery) {
    case "no-valid-overlay-generation": return new NoValidOverlayGenerationError();
    case "unfinished-disk": return new UnfinishedDiskError();
    case "older-computer": return new OlderComputerError();
    default: return new Error(`Kernel worker init failed: ${error}`);
  }
}

/** `Own` are the messages that only this host sends. */
export abstract class ComputerInternals<Own extends { type: string }> {
  protected abstract options: AllComputerOptions;
  readonly #terminalListeners = new Map<number, (data: Uint8Array) => void>();
  /** The terminals whose first output is on its way here, by process. */
  readonly #hearing = new Map<number, Promise<void>>();
  /** For messages to a developer. A bundler may rename the class. */
  protected abstract readonly hostName: string;
  protected initialized = false;
  protected workerStarted = false;
  protected shuttingDown = false;
  protected kernelFatalError: Error | null = null;
  protected persistenceShutdownFailure: string | null = null;
  /** How many bytes a read of a whole file may give. */
  protected maxVfsFileReadBytes = 0;
  protected linuxService?: Promise<LinuxService>;
  /** A start that has not made its Workers yet. */
  #preparing?: { cancel: AbortController; over: Promise<void> };
  /** Who waits for the kernel to start. */
  #starting: PromiseWithResolvers<void> | null = null;
  /** The kernel Worker is there, but said that it cannot start the kernel. */
  protected startRefused = false;
  protected ownedJobLifetime = createOwnedJobLifetime(true);
  /** Counts the processes that ended before anybody waited for them. */
  #exitSequence = 0;

  protected nextRequestId = 1;
  protected readonly pendingRequests = new Map<number, { resolve: (val: any) => void; reject: (err: Error) => void }>();
  /** The answers of which more is to come. */
  readonly #pieces = new Map<number, Uint8Array[]>();
  readonly #exitResolvers = new Map<number, { resolve: (status: number) => void; reject: (error: Error) => void }>();
  readonly #unclaimedExits = new Map<number, { status: number; sequence: number }>();
  readonly #lazyDownloadListeners = new Set<(event: LazyDownloadEvent) => void>();
  /** By their requests, whose answers go on until nobody listens. */
  readonly #following = new Map<number, { what: string; listener: (pieces: Uint8Array[]) => void }>();
  /** By the watched directory. */
  readonly #vfsWatches = new Map<string, { listeners: Set<(event: VfsChangeEvent) => void>; stop: () => void }>();
  readonly #syscallListeners = new Set<(event: SyscallTraceEvent) => void>();
  #syscallPollTimer: ReturnType<typeof setInterval> | null = null;
  readonly #destroyProgress = createDestroyProgressFanout();
  #diskStorage: DiskStorage = "enough";
  readonly #diskStorageListeners = new Set<(left: DiskStorage) => void>();
  #inputSource: InputSource | null = null;
  readonly #exportProgress = new Map<number, (progress: StagedRootfsImageProgress) => void>();
  /** The connections to servers in the computer. */
  readonly #guestConnections = new SharedPorts((message, transfer) => {
    if (this.kernelFatalError === null) this.sendToWorker(message, transfer);
  });

  /**
   * Kandelo exchange: offer files to the guest and receive what it
   * publishes. The same interface on Node.js and in the browser.
   */
  readonly exchange: ExchangeController = new ExchangeController({
    ask: (kind, name, values, body) => this.#askKernel("exchange request", kind, name, values, body),
    follow: (kind, listener) => this.#follow("watching the exchange", kind, "", listener),
    sendRange: (message, transfer) => this.sendToWorker(message, transfer),
  });

  // ── The start ──

  /** What both hosts tell the kernel Worker alike. */
  protected startMessage(
    { kernelMaxPages, memoryGroupTotalBytes, memoryGroupMaximumGroups }: RuntimeMemoryProfile,
    limits: { maxMemoryPages: number; maxProcessMemoryBytes: number },
  ) {
    const { options } = this;
    return {
      type: "init" as const,
      observeProcessGenerations: typeof options.onProcessGenerationEvent === "function",
      remoteNetwork: options.remoteNetwork,
      config: {
        ...limits,
        memoryGroups: {
          totalBytes: options.memoryGroups?.totalBytes ?? memoryGroupTotalBytes,
          maximumGroups: options.memoryGroups?.maximumGroups ?? memoryGroupMaximumGroups,
        },
        kernelMaxPages,
        rootfsMetadataBytes: options.rootfsMetadataBytes,
        exchange: { activation: options.exchange?.activation },
        forkCopy: options.forkCopy,
        directSyscalls: options.directSyscalls,
        devicesOpen: options.deviceAccess === "everyone",
        defaultThreadSlots: options.defaultThreadSlots,
        mostTasks: options.mostTasks,
      },
    };
  }

  /**
   * Run `start`. Until it calls `begin`, right before it makes the Workers,
   * nothing exists that `destroy()` could end, so `destroy()` cancels it.
   */
  protected async starting(start: (begin: () => void, canceled: AbortSignal) => Promise<void>): Promise<void> {
    if (this.#preparing !== undefined) throw new Error("The computer is already running, or starts");
    const cancel = new AbortController();
    const { promise: over, resolve } = Promise.withResolvers<void>();
    const preparing = this.#preparing = { cancel, over };
    const prepared = (): void => {
      if (this.#preparing === preparing) this.#preparing = undefined;
      resolve();
    };
    try {
      await start(() => {
        cancel.signal.throwIfAborted();
        prepared();
      }, cancel.signal);
    } finally {
      prepared();
    }
  }

  /** For `destroy()` while there are no Workers. Resolves once a start that was under way is over. */
  protected async cancelStart(): Promise<void> {
    this.#preparing?.cancel.abort(new Error("kernel host destroyed"));
    await this.#preparing?.over;
  }

  /** `send` tells the kernel Worker to start the kernel. Resolves when it has. */
  protected async startKernel(send: () => void): Promise<void> {
    this.startRefused = false;
    const starting = this.#starting = Promise.withResolvers<void>();
    try {
      send();
      await starting.promise;
    } finally {
      this.#starting = null;
    }
    this.initialized = true;
  }

  protected kernelStarted(): void { this.#starting?.resolve(); }

  /** It is not known how the kernel Worker is, if it is only starting. */
  protected failStart(error: Error): void { this.#starting?.reject(error); }

  // ── To and from the kernel Worker ──

  /** Throws the reason if the kernel has failed. */
  protected abstract sendToWorker(message: SharedToWorker | Own, transfer?: readonly unknown[]): void;

  /** Send a request that the kernel Worker answers, and wait for the answer. */
  protected ask(
    message: Unnumbered<SharedToWorker> | Unnumbered<Own>, transfer?: readonly unknown[],
  ): Promise<any> {
    const requestId = this.nextRequestId++;
    return this.request(requestId, { ...message, requestId } as SharedToWorker | Own, transfer);
  }

  protected request(requestId: number, message: SharedToWorker | Own, transfer?: readonly unknown[]): Promise<any> {
    return new Promise((resolve, reject) => {
      if (this.kernelFatalError !== null) {
        reject(this.kernelFatalError);
        return;
      }
      if (!this.workerStarted || (this.shuttingDown && message.type !== "destroy")) {
        reject(new Error("kernel host is not accepting requests"));
        return;
      }
      this.pendingRequests.set(requestId, { resolve, reject });
      try {
        this.sendToWorker(message, transfer);
      } catch (error) {
        this.pendingRequests.delete(requestId);
        reject(error);
      }
    });
  }

  /** Do what a message asks if both hosts do the same with it. */
  protected handleSharedMessage<Message extends { type: string }>(
    message: Message | SharedToOwner, realm: number,
  ): message is SharedToOwner {
    const shared = message as SharedToOwner;
    const { options } = this;
    switch (shared.type) {
      case "shared_port":
        this.#guestConnections.take(shared);
        return true;
      case "stdout":
        options.onStdout?.(shared.pid, shared.data);
        return true;
      case "stderr":
        options.onStderr?.(shared.pid, shared.data);
        return true;
      case "pty_output": {
        const { pid, data } = shared;
        if (options.onPtyOutput) options.onPtyOutput(pid, data);
        else this.#terminalListeners.get(pid)?.(data);
        return true;
      }
      case "exchange_range_request":
        this.exchange.handleRangeRequest(shared.source, shared.offset, shared.length);
        return true;
      case "response": {
        const pending = this.pendingRequests.get(shared.requestId);
        this.pendingRequests.delete(shared.requestId);
        if (shared.error) {
          const { errno } = shared;
          pending?.reject(errno === undefined ? new Error(shared.error) : Object.assign(new Error(shared.error), { errno }));
        }
        else pending?.resolve(shared.result);
        return true;
      }
      case "computer_answer": {
        const { requestId, pieces, end } = shared;
        const following = this.#following.get(requestId);
        if (following !== undefined) {
          following.listener(pieces);
          if (end === undefined) return true;
          this.#following.delete(requestId);
          console.error(`[${this.hostName}] ${following.what} failed (errno ${end})`);
          return true;
        }
        const pending = this.pendingRequests.get(requestId);
        const all = this.#pieces.get(requestId) ?? [];
        all.push(...pieces);
        if (end === undefined && pending !== undefined) {
          this.#pieces.set(requestId, all);
          return true;
        }
        this.#pieces.delete(requestId);
        this.pendingRequests.delete(requestId);
        if (end === 0) pending?.resolve(all);
        else pending?.reject(new ComputerRequestError(`errno ${end}`, end!));
        return true;
      }
      case "init_error":
        this.startRefused = true;
        this.failStart(startError(shared));
        return true;
      case "kernel_fatal":
        // WHY: after a trapped kernel export, Rust may retain an active global
        // transfer borrow. No later request or process completion is safe to
        // observe, so the Workers end once every waiter was rejected.
        this.failActiveComputer(new Error(`Kernel worker failed: ${shared.error}`));
        this.endFailedWorkers();
        return true;
      case "rootfs_image_export_progress":
        tell([this.#exportProgress.get(shared.requestId) ?? (() => {})], shared.progress);
        return true;
      case "process_generation_event":
        if (realm > 0) {
          deliverProcessGenerationEvent({ ...shared.event, realmId: realm }, options.onProcessGenerationEvent);
        }
        return true;
      case "proc_event":
        // A process of the computer started another or another program. What
        // this host starts is reported by its own `spawn`, and every end by
        // the "exit" message.
        options.onProcessEvent?.(shared.kind === "spawn"
          ? { kind: shared.kind, pid: shared.pid, ppid: shared.ppid }
          : { kind: shared.kind, pid: shared.pid });
        return true;
      case "gpu_device_state":
        try {
          options.onGpuDeviceState?.({ ...shared.state });
        } catch (error) {
          console.error(`[${this.hostName}] onGpuDeviceState callback failed:`, error);
        }
        return true;
      case "clipboard_state":
        options.onClipboardState?.({ ...shared.state });
        return true;
      case "host_diagnostic": {
        const { pid, source, message: text, status } = shared;
        options.onHostDiagnostic?.({ pid, source, message: text, ...(status === undefined ? {} : { status }) });
        return true;
      }
      case "lazy_download":
        tell([options.onLazyDownload ?? (() => {}), ...this.#lazyDownloadListeners], shared.event);
        return true;
      case "disk_storage":
        this.#diskStorage = shared.left;
        tell(this.#diskStorageListeners, shared.left);
        return true;
      case "destroy_progress":
        this.#destroyProgress.emit(shared.event);
        return true;
      default: {
        shared satisfies never;
        return false;
      }
    }
  }

  // ── Programs ──

  /**
   * Run a program: a file of the computer, or its bytes, which the computer need
   * not have. Resolves once it has started, with how it ends.
   */
  async spawn(
    program: string | ArrayBuffer | Uint8Array, argv: string[], options: InternalSpawnOptions = {},
  ): Promise<{ pid: number; exit: Promise<number> }> {
    const { pty = false, ownedJob, env, ptyRows, ptyCols, stdin = pty ? "open" : new Uint8Array(), ...how } = options;
    // The caller keeps its bytes.
    const file = typeof program === "string" ? program : program instanceof Uint8Array
      ? new Uint8Array(program).buffer : program.slice(0);
    const startedAfter = this.#exitSequence;
    const pid = await this.ask({
      type: "run_program", program: file, ownedJob, hear: pty && this.options.onPtyOutput !== undefined,
      order: encodeOwnerProgram({
        ...how, argv, env: this.environment(env), terminal: pty ? { rows: ptyRows, columns: ptyCols } : undefined,
      }),
      stdin: pty || stdin === "open" ? undefined : stdin,
    }, typeof file === "string" ? [] : [file]) as number;
    const exit = this.#exitOf(pid, startedAfter);
    this.options.onProcessEvent?.({ kind: "spawn", pid });
    return { pid, exit };
  }

  /** The environment of a program that is to have `given`. */
  protected environment(given: readonly string[] = []): string[] {
    return withVariables(given, CERTIFICATES);
  }

  // ── The end of processes and of the computer ──

  /** Process `pid` has ended. */
  protected takeExit(pid: number, status: number): void {
    // Its owner has asked for the output, which comes before the end.
    const hearing = this.#hearing.get(pid);
    if (hearing) {
      void hearing.then(() => this.takeExit(pid, status));
      return;
    }
    const resolver = this.#exitResolvers.get(pid);
    if (resolver) {
      this.#exitResolvers.delete(pid);
      resolver.resolve(status);
    } else {
      this.#unclaimedExits.set(pid, { status, sequence: ++this.#exitSequence });
      for (const oldest of this.#unclaimedExits.keys()) {
        if (this.#unclaimedExits.size <= 256) break;
        this.#unclaimedExits.delete(oldest);
      }
    }
    this.options.onProcessEvent?.({ kind: "exit", pid, exitStatus: status });
  }

  /**
   * How process `pid` ends, or has ended since `#exitSequence` was
   * `startedAfter`, before its start was known here.
   */
  #exitOf(pid: number, startedAfter: number): Promise<number> {
    const unclaimed = this.#unclaimedExits.get(pid);
    this.#unclaimedExits.delete(pid);
    if (unclaimed !== undefined && unclaimed.sequence > startedAfter) return Promise.resolve(unclaimed.status);
    const exit = new Promise<number>((resolve, reject) => {
      if (this.kernelFatalError !== null) reject(this.kernelFatalError);
      else this.#exitResolvers.set(pid, { resolve, reject });
    });
    // Nobody need wait for it. Node.js would otherwise end the owner's process
    // when the computer ends before the program.
    exit.catch(() => {});
    return exit;
  }

  abstract destroy(): Promise<void>;

  /** End the Workers of a kernel that failed. Must not throw. */
  protected abstract endFailedWorkers(): void;

  /** Tell people of a kernel Worker that cannot say it itself. It is no output of
   * a program. */
  protected reportWorkerFailure(message: string, source = "kernel worker"): void {
    const diagnostic: HostDiagnostic = { pid: 0, source, message: `[${this.hostName}] ${message}` };
    console.error(diagnostic.message);
    this.report(diagnostic);
  }

  protected report(diagnostic: HostDiagnostic): void {
    try {
      this.options.onHostDiagnostic?.(diagnostic);
    } catch (error) {
      console.error(`[${this.hostName}] onHostDiagnostic callback failed:`, error);
    }
  }

  /** Have the kernel Worker end what it has, if it can. Returns what went wrong,
   * and whether it answered. */
  protected async endGracefully(
    persistent: boolean, timeoutMs: number,
  ): Promise<{ failure?: string; answered: boolean }> {
    const { failure, result } = await awaitGracefulKernelRealmDestroyOutcome(
      () => this.ask({ type: "destroy" }), persistent ? PERSISTENT_KERNEL_REALM_DESTROY_TIMEOUT_MS : timeoutMs);
    if (result !== null) this.persistenceShutdownFailure = result.persistenceSyncFailure ?? null;
    return { failure, answered: result !== null };
  }

  /** The kernel can no longer be asked anything. */
  protected failActiveComputer(error: Error): void {
    if (this.kernelFatalError !== null) return;
    this.kernelFatalError = error;
    this.failStart(error);
    this.stopObserving();
    void this.linuxService?.then((service) => service.close()).catch(() => {});
    this.forgetRequests(error);
  }

  /** First part of the end: stop what sends to the computer by itself. */
  protected stopObserving(): void {
    this.#inputSource?.stop();
    this.#inputSource = null;
    this.#stopSyscallPoll();
    this.#syscallListeners.clear();
  }

  protected async closeLinuxService(): Promise<void> {
    await this.linuxService?.then((service) => service.close()).catch((error: unknown) => {
      console.warn("Linux service shutdown failed", error);
    });
    this.linuxService = undefined;
  }

  /** Reject what waits for the kernel Worker, or for the end of a program, with `reason`. */
  protected forgetRequests(reason: Error): void {
    this.failStart(reason);
    for (const { reject } of this.pendingRequests.values()) reject(reason);
    this.pendingRequests.clear();
    this.#pieces.clear();
    for (const { reject } of this.#exitResolvers.values()) reject(reason);
    this.#exitResolvers.clear();
    this.#unclaimedExits.clear();
  }

  /** Last part of the end. */
  protected forgetListeners(): void {
    this.#lazyDownloadListeners.clear();
    this.#destroyProgress.clear();
    this.#following.clear();
    this.#vfsWatches.clear();
    this.#terminalListeners.clear();
    this.#hearing.clear();
  }

  /** Say what went wrong while the computer ended, if anything did. */
  protected reportDestroyFailure(graceful: string | undefined, termination: string | undefined, fallback: string): void {
    if (!graceful && !termination) return;
    const reasons = [graceful, termination].filter(Boolean).join("; ");
    const diagnostic: HostDiagnostic = {
      pid: 0,
      source: "kernel worker destroy",
      message: `[${this.hostName}] ${reasons}${termination ? "" : `; ${fallback}`}`,
    };
    console.warn(diagnostic.message);
    this.report(diagnostic);
  }

  getPersistenceShutdownFailure(): string | null {
    return this.persistenceShutdownFailure;
  }

  /** Subscribe to teardown progress while `destroy()` reaps processes. */
  subscribeDestroyProgress(cb: (event: DestroyProgressEvent) => void): () => void {
    return this.#destroyProgress.subscribe(cb);
  }

  // ── Images ──

  /** Write `/` to a new file while no program runs. */
  protected async exportTo(
    file: string | OpfsFileReference, onProgress?: (progress: StagedRootfsImageProgress) => void,
  ): Promise<ImageIntegrity> {
    const result = await this.#export({ file }, onProgress);
    if (!isImageIntegrity(result)) throw new Error("kernel worker returned invalid rootfs image integrity");
    return result;
  }

  /** The same as an image that starts anywhere. Programs may go on meanwhile. */
  protected async exportPortableTo(
    file: string | OpfsFileReference, onProgress?: (progress: StagedRootfsImageProgress) => void,
  ): Promise<{ length: number }> {
    return await this.#export({ file, portable: true }, onProgress) as { length: number };
  }

  async #export(
    what: { file: string | OpfsFileReference; portable?: true }, onProgress?: (progress: StagedRootfsImageProgress) => void,
  ): Promise<unknown> {
    if (!this.initialized) throw new Error("rootfs export requires an initialized kernel");
    const requestId = this.nextRequestId++;
    if (onProgress) this.#exportProgress.set(requestId, onProgress);
    try {
      return await this.request(requestId, {
        type: "export_rootfs_image_to_file", requestId, ...what, reportProgress: onProgress !== undefined,
      });
    } finally {
      this.#exportProgress.delete(requestId);
    }
  }

  // ── Files ──

  /** Send the kernel a request, about the file `path` if it is about one.
   * `what` names the request if it fails. */
  async #askKernel(
    what: string, kind: number, path = "", values?: readonly (number | bigint)[], body?: Uint8Array,
  ): Promise<Uint8Array[]> {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    if (!this.initialized) throw new Error(`${what} requires an initialized kernel`);
    const record = encodeComputerRequest(kind, path, values, body);
    try {
      return await this.ask({ type: "computer_request", record }, buffersToTransfer([record]));
    } catch (error) {
      if (!(error instanceof ComputerRequestError)) throw error;
      const more = error.errno === ERRNO.EFBIG && kind === COMPUTER_REQUEST.readFile
        ? `: Whole-file read exceeds its ${values![1]}-byte memory allowance; use ranged reads` : "";
      throw new ComputerRequestError(`${what} failed${path && `: ${path}`} (errno ${error.errno})${more}`, error.errno);
    }
  }

  async #readFile(path: string, offset: number, length: number, whole: boolean, retryDownload = true) {
    try {
      return readFileAnswer(await this.#askKernel(
        "rootfs read", COMPUTER_REQUEST.readFile, path, [offset, length, whole ? 1 : 0, retryDownload ? 0 : 1]));
    } catch (error) {
      if (isAbsent(error) || (error instanceof ComputerRequestError && error.errno === ERRNO.EISDIR)) return null;
      throw error;
    }
  }

  /**
   * Read a regular file of the computer, following symlinks. `null` means that
   * no such file is there. A file that is fetched on demand is fetched first.
   */
  async readFileFromVfs(path: string): Promise<Uint8Array | null> {
    return (await this.#readFile(path, 0, this.maxVfsFileReadBytes, true))?.data ?? null;
  }

  /** `readFileFromVfs` with the file's permission bits, to restore it later. */
  async readFileSnapshotFromVfs(path: string): Promise<VfsFileSnapshot | null> {
    const file = await this.#readFile(path, 0, this.maxVfsFileReadBytes, true);
    return file && { data: file.data, mode: file.mode & FILE_MODES.S_MODE_BITS };
  }

  /**
   * Read up to `length` bytes of a regular file from `offset` on. A download
   * that failed before is tried again, unless `retryDownload` is false.
   */
  async readFileRangeFromVfs(
    path: string, offset: number, length: number, { retryDownload }: { retryDownload?: boolean } = {},
  ): Promise<Uint8Array | null> {
    assertVfsFileRange(offset, length);
    return (await this.#readFile(path, offset, length, false, retryDownload))?.data ?? null;
  }

  /**
   * Have every download that failed tried again when a file next needs it. Then
   * read many files without `retryDownload`: a package that is gone costs one
   * wait, and not one for each of its files.
   */
  async retryDownloads(): Promise<void> {
    await this.#askKernel("retrying downloads", COMPUTER_REQUEST.retryDownloads);
  }

  /**
   * List a directory of the computer. `null` means that it does not exist.
   * Entries are described without following a final symlink.
   *
   * `madeAt` is for a computer that was made of an image that a person has: when
   * that was, in milliseconds since 1970. An old disk of such a computer does not
   * say which files came with the image; the kernel then goes by this time.
   */
  async readDirFromVfs(path: string, madeAt = 0): Promise<VfsDirEntrySnapshot[] | null> {
    const values = [Math.floor(madeAt / 1000), Math.floor(madeAt % 1000) * 1_000_000];
    try {
      return readListing(await this.#askKernel("rootfs listing", COMPUTER_REQUEST.listDirectory, path, values));
    } catch (error) {
      if (isAbsent(error)) return null;
      throw error;
    }
  }

  /** Describe a file of the computer, following symlinks. `null` means that it does not exist. */
  async statVfsPath(path: string): Promise<VfsPathStat | null> {
    try {
      return readDescription(await this.#askKernel("rootfs stat", COMPUTER_REQUEST.describeFile, path));
    } catch (error) {
      if (isAbsent(error)) return null;
      throw error;
    }
  }

  /**
   * Create or replace a regular file of the computer. Its directory must exist.
   * The kernel writes it, so running programs see the change; do not write a
   * file that one of them may be using. A saved computer has it on its disk
   * when this resolves.
   */
  async writeFileToVfs(path: string, data: Uint8Array, mode = 0o644): Promise<void> {
    const values = [mode & FILE_MODES.S_MODE_BITS, data.byteLength, 0, 1];
    await this.#askKernel("rootfs write", COMPUTER_REQUEST.writeFile, path, values, data);
  }

  /**
   * Give a directory of the computer an owner and a mode, making it and the
   * directories above it if they are missing. Those above belong to root.
   */
  async prepareVfsDirectory(path: string, mode: number, uid = 0, gid = 0): Promise<void> {
    const values = [mode & FILE_MODES.S_MODE_BITS, uid, gid, 1];
    await this.#askKernel("rootfs directory", COMPUTER_REQUEST.prepareDirectory, path, values);
  }

  /** Remove a file of the computer. Returns false if there was none. */
  async unlinkFileFromVfs(path: string): Promise<boolean> {
    try {
      await this.#askKernel("rootfs unlink", COMPUTER_REQUEST.removeFile, path);
      return true;
    } catch (error) {
      if (error instanceof ComputerRequestError && error.errno === ERRNO.ENOENT) return false;
      throw error;
    }
  }

  /**
   * Hear of changes that programs of the computer make to paths under `prefix`.
   * The kernel keeps them only while somebody listens.
   *
   * What programs outside Kandelo change in a mounted host directory is
   * NOT reported, and nothing says so: read the directory again when its
   * contents matter (docs/architecture.md, "Changes that outside programs make
   * are not reported").
   */
  subscribeVfsChanges(prefix: string, cb: (event: VfsChangeEvent) => void): () => void {
    assertVfsWatchPrefix(prefix);
    let watch = this.#vfsWatches.get(prefix);
    if (watch === undefined) {
      if (this.#vfsWatches.size >= MAX_VFS_WATCH_PREFIXES) throw new Error("Filesystem watch capacity reached (16 prefixes)");
      const listeners = new Set<(event: VfsChangeEvent) => void>();
      const stop = this.#follow(`watching ${prefix}`, COMPUTER_REQUEST.watch, prefix, (pieces) => {
        for (const change of readChanges(pieces)) tell(listeners, change);
      });
      watch = { listeners, stop };
      this.#vfsWatches.set(prefix, watch);
    }
    const { listeners, stop } = watch;
    listeners.add(cb);
    return () => {
      if (!listeners.delete(cb) || listeners.size > 0) return;
      this.#vfsWatches.delete(prefix);
      stop();
    };
  }

  /** Give `listener` each part of an answer that goes on, until the function this returns is called. */
  #follow(what: string, kind: number, name: string, listener: (pieces: Uint8Array[]) => void): () => void {
    const requestId = this.nextRequestId++;
    this.sendToWorker({ type: "computer_request", requestId, record: encodeComputerRequest(kind, name) });
    this.#following.set(requestId, { what, listener });
    return () => {
      if (this.#following.delete(requestId)) this.sendToWorker({ type: "computer_request_end", requestId });
    };
  }

  /** Hear how far files are that the computer fetches when they are first read. */
  subscribeLazyDownloads(cb: (event: LazyDownloadEvent) => void): () => void {
    this.#lazyDownloadListeners.add(cb);
    return () => { this.#lazyDownloadListeners.delete(cb); };
  }

  /** What is left of the room for this computer's disk, if it is a saved one. */
  getDiskStorage(): DiskStorage {
    return this.#diskStorage;
  }

  onDiskStorageChange(listener: (left: DiskStorage) => void): () => void {
    this.#diskStorageListeners.add(listener);
    return () => { this.#diskStorageListeners.delete(listener); };
  }

  /**
   * An image of the computer's root filesystem for a later start. Every guest
   * process must have ended. Scratch and device mounts are not in it.
   */
  async exportRootfsImage(): Promise<Uint8Array> {
    if (!this.initialized) throw new Error("rootfs export requires an initialized kernel");
    const image: unknown = await this.ask({ type: "export_rootfs_image" });
    if (!(image instanceof Uint8Array)) throw new Error("kernel worker returned an invalid rootfs image");
    return image;
  }

  // ── Processes ──

  /** End a process at once, without its signal handlers. */
  async terminateProcess(pid: number, status = -1): Promise<void> {
    await this.ask({ type: "terminate_process", pid, status });
    const resolver = this.#exitResolvers.get(pid);
    this.#exitResolvers.delete(pid);
    resolver?.resolve(status);
  }

  /**
   * Send a POSIX signal to `pid`, as another process could. Resolves false if
   * there is no such process.
   */
  async signalProcess(pid: number, signum: number): Promise<boolean> {
    return await this.#askProcess("signal", COMPUTER_REQUEST.signal, [pid, signum]) !== null;
  }

  /** The computer's processes. */
  async enumProcs(): Promise<ProcessSnapshot[]> {
    return readProcesses(await this.#askKernel("process list", COMPUTER_REQUEST.listProcesses));
  }

  /**
   * The text of `/proc/[pid]/maps`, one line for each mapping. `null` means
   * that there is no such process.
   */
  async readProcMaps(pid: number): Promise<string | null> {
    const pieces = await this.#askProcess("process maps", COMPUTER_REQUEST.processMaps, [pid]);
    return pieces && new TextDecoder().decode(joinPieces(pieces));
  }

  /**
   * How often a process forked, for tests that check that `posix_spawn` did
   * not. `u64::MAX` means that there is no such process.
   */
  async getForkCount(pid: number): Promise<bigint> {
    const pieces = await this.#askProcess("fork count", COMPUTER_REQUEST.forkCount, [pid]);
    return pieces === null ? 0xffff_ffff_ffff_ffffn : BigInt(new AnswerReader(joinPieces(pieces)).number());
  }

  /** Ask about the process whose number is the first of `values`. `null` means
   * that there is none. */
  async #askProcess(what: string, kind: number, values: readonly number[]): Promise<Uint8Array[] | null> {
    try {
      return await this.#askKernel(what, kind, "", values);
    } catch (error) {
      if (isGone(error)) return null;
      throw error;
    }
  }

  /** Read bounded output and observed termination of a worker-owned command family. */
  readOwnedJob(jobId: string, offset?: number, limit?: number, cancel = false): Promise<OwnedJobRead> {
    return this.ask({ type: cancel ? "cancel_owned_job" : "read_owned_job", jobId, offset, limit });
  }

  /** Forget a finished job's record and free its slot. Rejects while the family is live. */
  async releaseOwnedJob(jobId: string): Promise<void> {
    await this.ask({ type: "release_owned_job", jobId });
  }

  getOwnedJobLifetime() {
    return this.ownedJobLifetime.token;
  }

  /** Hear of the computer's system calls. They are only traced while somebody listens. */
  subscribeSyscalls(cb: (event: SyscallTraceEvent) => void): () => void {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    if (!this.workerStarted || this.shuttingDown) throw new Error("kernel host is not accepting requests");
    this.#syscallListeners.add(cb);
    if (this.#syscallListeners.size === 1) {
      void this.#traceSyscalls(true);
      this.#syscallPollTimer ??= setInterval(() => { void this.#traceSyscalls(true); }, 250);
    }
    return () => {
      if (!this.#syscallListeners.delete(cb) || this.#syscallListeners.size > 0) return;
      this.#stopSyscallPoll();
      void this.#traceSyscalls(false);
    };
  }

  #stopSyscallPoll(): void {
    if (this.#syscallPollTimer !== null) clearInterval(this.#syscallPollTimer);
    this.#syscallPollTimer = null;
  }

  /** Let the kernel record system calls or stop it, and take those that it has. */
  async #traceSyscalls(on: boolean): Promise<void> {
    let events: SyscallTraceEvent[];
    try {
      events = readSyscallTrace(await this.#askKernel("syscall trace", COMPUTER_REQUEST.traceSyscalls, "", [on ? 1 : 0]));
    } catch {
      return;
    }
    for (const event of events) tell(this.#syscallListeners, event);
  }

  // ── Input, terminals and screens ──

  /** Give a process more to read from its standard input, which stays open. */
  appendStdinData(pid: number, data: Uint8Array): void {
    this.#giveInput(pid, data, false);
  }

  /** Give a process all of its standard input: it ends after these bytes. */
  setStdinData(pid: number, data: Uint8Array): void {
    this.#giveInput(pid, data, true);
  }

  #giveInput(pid: number, data: Uint8Array, last: boolean): void {
    this.#tellKernel("standard input", COMPUTER_REQUEST.giveInput, [pid, data.byteLength, last ? 1 : 0], data);
  }

  /** Type into the terminal of a process. */
  ptyWrite(pid: number, data: Uint8Array): void {
    this.#tellKernel("terminal input", COMPUTER_REQUEST.type, [pid, data.byteLength], data);
  }

  ptyResize(pid: number, rows: number, cols: number): void {
    this.#tellKernel("terminal size", COMPUTER_REQUEST.resizeTerminal, [pid, rows, cols]);
  }

  ptyClose(pid: number): void {
    this.#tellKernel("end of a terminal", COMPUTER_REQUEST.closeTerminal, [pid]);
  }

  /** Hear what the program on the terminal of `pid` writes, also what it wrote
   * before this call: it runs already when `spawn` says its number. Until then
   * the terminal keeps it, and once that is full, who writes there waits. */
  onPtyOutput(pid: number, callback: (data: Uint8Array) => void): void {
    this.#terminalListeners.set(pid, callback);
    if (this.options.onPtyOutput) return;
    const hearing: Promise<void> = this.ask({ type: "hear_terminal", pid }).catch((error: unknown) => {
      if (!this.shuttingDown && this.kernelFatalError === null) {
        console.warn(`[${this.hostName}] terminal output of process ${pid} failed:`, error);
      }
    }).then(() => {
      if (this.#hearing.get(pid) === hearing) this.#hearing.delete(pid);
    });
    this.#hearing.set(pid, hearing);
  }

  /** Processes for which input was thrown away, and the page was told so. */
  readonly #inputDropped = new Set<number>();

  /** Send a request about the process whose number is the first of `values`,
   * and go on. It may end meanwhile: a key can come just after that. */
  #tellKernel(what: string, kind: number, values: readonly number[], body?: Uint8Array): void {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    this.#askKernel(what, kind, "", values, body).catch((error: unknown) => {
      if (isGone(error)) return;
      const pid = values[0]!;
      if (error instanceof ComputerRequestError && error.errno === ERRNO.EPIPE) {
        if (this.#inputDropped.has(pid)) return;
        this.#inputDropped.add(pid);
        console.warn(`[${this.hostName}] nobody reads the standard input of process ${pid}; later input for it is not reported`);
      } else if (!this.shuttingDown && this.kernelFatalError === null) {
        console.warn(`[${this.hostName}] ${what} for process ${pid} failed:`, error);
      }
    });
  }

  /** Pass events at the host's keyboard and pointer to the kernel
   *  (`input/host-input.ts`). */
  reportInput(records: Uint8Array): void {
    if (this.kernelFatalError !== null) throw this.kernelFatalError;
    this.#askKernel("input report", COMPUTER_REQUEST.reportInput, "", [records.byteLength], records).catch((error: unknown) => {
      if (!this.shuttingDown && this.kernelFatalError === null) console.warn(`[${this.hostName}]`, error);
    });
  }

  /** Let `source` feed this computer, in place of the one before. */
  attachInputSource(source: InputSource): void {
    this.#inputSource?.stop();
    this.#inputSource = source;
    source.start((records) => this.reportInput(records));
  }

  /**
   * Report the display that a CRTC is shown on. The kernel derives the
   * connector's preferred mode from it (`runtime_core::dri::modes`), and the
   * size at which the presenter draws. This resolves with both, or with
   * undefined if there is no such CRTC.
   *
   * Without `grid`, `width` x `height` is the display in device pixels (a
   * ResizeObserver's `devicePixelContentBoxSize`), and `physicalMm` its
   * physical size, from which a compositor derives its output scale. With
   * `grid` it is a reference grid (CSS pixels over the image's scale), which
   * has no physical size; the presenter then draws at the mode. A size of
   * zero, as a hidden pane has, changes nothing.
   */
  async kmsSetDisplaySize(
    crtcId: number,
    width: number,
    height: number,
    physicalMm?: { width: number; height: number },
    grid?: KmsDisplayGrid,
  ): Promise<KmsDisplayReportResult | undefined> {
    const whole = (value = 0) => value >= 1 ? Math.min(Math.round(value), 0xffff_ffff) : 0;
    const both = (size?: { width: number; height: number }, scale = 1) => {
      const [across, down] = [whole(size?.width), whole(size?.height)];
      return across === 0 || down === 0 ? 0n : halves(whole(size!.width * scale), whole(size!.height * scale));
    };
    const values = [halves(crtcId, grid ? 1 : 0), both({ width, height }, 256), both(grid?.maximum), both(physicalMm)];
    try {
      const reader = new AnswerReader(joinPieces(
        await this.#askKernel("display report", COMPUTER_REQUEST.reportDisplay, "", values)));
      const size = () => ({ width: reader.word(), height: reader.word() });
      const mode = size(), display = size();
      return { mode, ...(display.width === 0 ? {} : { display }) };
    } catch (error) {
      if (error instanceof ComputerRequestError && error.errno === ERRNO.ENXIO) return undefined;
      throw error;
    }
  }

  /** Let the kernel Worker write `commit_count` and `last_frame_us` of a CRTC
   *  into slots 5 and 6 of `stats` at each vblank. */
  kmsAttachStats(crtcId: number, stats: SharedArrayBuffer): void {
    this.sendToWorker({ type: "kms_attach_stats", crtcId, stats });
  }

  /**
   * Offer `text` as the host clipboard to the guest's clipboard agent
   * (`/dev/kandelo/clipboard`, read by kclipd on the Sway desktops).
   * Resolves once the agent has installed it as the desktop's selection, or
   * with the reason it could not — no agent running, over the 1 MiB cap,
   * an agent error, or no answer within the timeout. CRLF line endings
   * become LF; the text is never truncated.
   */
  async offerClipboardText(text: string, options: { timeoutMs?: number } = {}): Promise<ClipboardOfferResult> {
    const bytes = encodeClipboardText(text);
    if (bytes === null) return { ok: false, reason: "too-large" };
    const values = [bytes.byteLength, options.timeoutMs ?? 0];
    return this.#askKernel("clipboard offer", COMPUTER_REQUEST.offerText, "", values, bytes)
      .then(readOfferAnswer, offerRefusal);
  }

  /**
   * Copy-out: resolve with the next selection the guest desktop reports
   * (through its clipboard agent), or `timeout`. Call it before delivering
   * the copy chord, so the guest's copy is the change it waits for.
   */
  waitForGuestClipboardText(options: { timeoutMs?: number } = {}): Promise<GuestClipboardResult> {
    // The kernel has checked that it is UTF-8.
    return this.#askKernel("clipboard copy", COMPUTER_REQUEST.nextSelection, "", [options.timeoutMs ?? 0])
      .then((pieces) => ({ ok: true as const, text: new TextDecoder().decode(joinPieces(pieces)) }), selectionRefusal);
  }

  /**
   * The text that the desktop copied last, at once: for a user who asks for a
   * copy that `onClipboardState` told of. `no-agent` if there is none any more.
   */
  guestClipboardText(): Promise<GuestClipboardResult> {
    return this.#askKernel("clipboard copy", COMPUTER_REQUEST.nextSelection, "", [0, 1])
      .then((pieces) => ({ ok: true as const, text: new TextDecoder().decode(joinPieces(pieces)) }), selectionRefusal);
  }

  // ── Network ──

  /**
   * Send an HTTP request to the server on `port` in this computer, or, with
   * `options.hostname`, on another computer of its session, and resolve with
   * the response. A page's or an embedder's own network is not reached.
   */
  fetchInKernel(
    port: number,
    request: HttpRequest,
    options?: { timeoutMs?: number; maxResponseBytes?: number; hostname?: string },
  ): Promise<HttpResponse> {
    const { timeoutMs, maxResponseBytes, hostname } = options ?? {};
    return this.ask({ type: "http_request", port, request, timeoutMs, maxResponseBytes, hostname });
  }

  /**
   * Connect to the server on `port` in this computer, as a client on
   * 127.0.0.1 would. Rejects if no program listens there.
   */
  async connectToGuest(port: number): Promise<GuestTcpConnection> {
    const requestId = this.nextRequestId++;
    const connection = embedderConnection(this.#guestConnections.open(requestId));
    try {
      await this.request(requestId, { type: "guest_tcp_connect", requestId, port, stream: requestId });
    } catch (error) {
      connection.abort();
      throw error;
    }
    return connection;
  }

  /** Resolves once a program in this computer listens on TCP port `port`. */
  async whenListening(port: number): Promise<void> {
    await this.ask({ type: "when_listening", port });
  }

  /**
   * Answer this computer's guest TCP connects to `address`:`port` in this
   * thread, like QEMU's `guestfwd` (networking/host-tcp-service.ts). Each
   * connection reaches `onConnection` as Web streams. Only this computer's
   * guests can reach the service, never a network session's members.
   */
  async serveHostTcp(
    address: string,
    port: number,
    onConnection: (connection: HostTcpConnection) => void,
  ): Promise<HostTcpService> {
    const { port1, port2 } = new MessageChannel();
    const service = new HostTcpServiceEndpoint(parseHostTcpServiceAddress(address), port, port1, onConnection);
    try {
      await this.registerHostTcpService(address, port, port2);
    } catch (error) {
      service.close();
      throw error;
    }
    return service;
  }

  protected async registerHostTcpService(address: string, port: number, servicePort: MessagePort): Promise<void> {
    if (!validHostTcpServicePort(port)) throw new Error(`invalid host TCP service port: ${port}`);
    const addr = Array.from(parseHostTcpServiceAddress(address));
    await this.ask({ type: "host_tcp_service_add", address: addr, port, servicePort }, [servicePort]);
  }

  protected netGatewayModule(): Promise<WebAssembly.Module> {
    return this.ask({ type: "net_gateway_module" });
  }

  /** Start a network session hosted by this running computer; resolves with
   *  its session address. */
  hostRemoteNetwork(): Promise<string> {
    return this.ask({ type: "remote_network_host" });
  }

  /** Join a session over a connected peer's byte bridge to its host;
   *  resolves with the address the host assigned. */
  joinRemoteNetwork(peer: RemoteSegmentPeer): Promise<string> {
    return this.ask({ type: "remote_network_join", peer }, [peer.port]);
  }

  /** Transfer a connected peer's byte bridge to the forwarding kernel worker. */
  attachRemotePeer(peer: RemoteSegmentPeer): Promise<number> {
    return this.ask({ type: "remote_network_attach", peer }, [peer.port]);
  }

  /** The session of this computer: its state, members and endpoints. */
  remoteNetworkSnapshot(): Promise<RemoteSessionSnapshot> {
    return this.ask({ type: "remote_network_snapshot" });
  }

  /** Leave the session. Its address disappears and its streams reset. */
  async leaveRemoteNetwork(): Promise<void> {
    await this.ask({ type: "remote_network_leave" });
  }

  // ── How the computer is doing ──

  /** The size of the kernel's own memory in pages of 64 KiB, without any program's. */
  async getKernelMemoryPages(): Promise<number> {
    const pieces = await this.#askKernel("kernel memory", COMPUTER_REQUEST.kernelMemory);
    return new AnswerReader(joinPieces(pieces)).number() / 65_536;
  }

  /**
   * One record for each live memory group, in the kernel's order. Its extent
   * is capacity, not the memory in use. Rejects with EAGAIN while the guest's
   * allocator is busy; ask again.
   */
  async getMemoryGroupUsage(): Promise<readonly MemoryGroupUsage[]> {
    return validateMemoryGroupUsageList(await this.ask({ type: "get_memory_group_usage" }));
  }

  /** Configured memory of active and starting Linux instances, in bytes. */
  async getLinuxMemoryUsage(): Promise<{ instances: number; configuredBytes: number } | null> {
    return (await this.linuxService)?.memoryUsage() ?? null;
  }

  /** Counters of the kernel Worker's cache of compiled programs: how many it
   *  compiled, used again and keeps. For diagnosis only. */
  getWasmModuleCacheStats(): Promise<WasmModuleCacheStats> {
    return this.ask({ type: "get_wasm_module_cache_stats" });
  }

  /** For each system call offered to the kernel in the programs' own Workers,
   *  how many it served and how many it passed on. For diagnosis only. */
  async getDirectSyscallCounts(): Promise<DirectSyscallCount[]> {
    return readSyscallCounts(await this.#askKernel("syscall counts", COMPUTER_REQUEST.syscallCounts));
  }

  /**
   * Start a new GPU worker after a device reset, and set the renderer again
   * once it is ready. The kernel does this by itself until its restart limit
   * (three resets in 60 s); this is for after that. Nothing without a renderer.
   */
  async restartGpu(): Promise<void> {
    await this.ask({ type: "restart_gpu" });
  }

  /** The GPU device's state, and how many workers and resets it had. `null`
   *  on a computer without one. For diagnosis only. */
  getGpuStatus(): Promise<KgpuHostStatus | null> {
    return this.ask({ type: "get_gpu_status" });
  }
}
