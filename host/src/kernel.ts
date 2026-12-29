/**
 * Loads the kernel and gives it what it imports. The imports for files, for the
 * network, for the memory of processes and for that of memory groups have files
 * of their own.
 */
import { DEFAULT_KERNEL_MAX_PAGES, readImportedMemoryLimits } from "./constants";
import { readImportSignatures, type ImportSignature } from "./direct/wasm-import-signatures";
import { DriCleanupFault } from "./dri/cleanup-fault.js";
import { KmsRegistry } from "./dri/kms-registry";
import { FramebufferRegistry } from "./framebuffer/registry";
import { DRI_CLEANUP_COMPLETE, ERRNO, ST_RDONLY } from "./generated/abi";
import { groupMemoryImports } from "./group-memory-imports";
import { GroupMemoryResources } from "./group-memory-resources";
import { createHeapSafepointImport } from "./heap-safepoint";
import type { HostDiagnostic } from "./host-diagnostic.js";
import { HostFileImports } from "./host-file-imports";
import { negErrno } from "./host-file-records";
import { createKernelEntryGatedInstance, isKernelExportFailure, KernelEntryGate } from "./kernel-entry-gate";
import { allocateKernelScratchRegion, checkedWasmPointer, KernelScratchError, type KernelScratchRegion } from "./kernel-scratch";
import { LentMemory, type KernelPointer } from "./lent-memory";
import { networkImports } from "./network-imports";
import type { ProcessAddressSpace } from "./process-address-space";
import { processMemoryImports } from "./process-memory-imports";
import { recordComparisonMemoryShape } from "./process-snapshot-comparator";
import type { HostFiles, KernelConfig, NetworkStreams, PlatformIO } from "./types";
import { type DiskFiles, OpenFiles } from "./vfs/disk-files";
import type { RootfsResolution } from "./vfs/deferred-fetch";
import type { ResolvedStore } from "./vfs/resolved-store";

export type { KernelPointer };

const { EFAULT, EIO, ENAMETOOLONG, ENOMEM, ENOSYS, EOPNOTSUPP, EOVERFLOW } = ERRNO;
/** The most that is kept of a buffer for reads. */
const STAGING_BYTES = 64 * 1024;

interface WasmPosixKernelRuntimeAccess {
  readonly gate: KernelEntryGate;
  readonly instance: () => WebAssembly.Instance | null;
  readonly memory: () => WebAssembly.Memory | null;
  readonly groupMemory: (resource: bigint) => WebAssembly.Memory;
  /** Hear each backing the kernel drops (`host_group_memory_drop`), by its
   * resource. The kernel ends a group it created by rule, so the owner of
   * the transports learns it here. The listener only detaches host objects. */
  readonly onGroupMemoryDropped: (listener: (resource: bigint, bytes: number) => void) => void;
  /** Compiled kernel module (in-thread kernel instances). */
  readonly module: () => WebAssembly.Module | null;
  /** TLS block size and alignment for in-thread instances, or null. */
  readonly directTls: () => { size: number; align: number } | null;
  /** Address of the kernel memory's grow gate (in-thread kernels only). */
  readonly directGrowGate: () => number | null;
  /** The kernel module's import signatures (in-thread kernels only). */
  readonly directImports: () => ImportSignature[] | null;
  /** What to do when a kernel entry leaves calls that can go on. */
  readonly setDirectSettle: (settle: () => void) => void;
  /**
   * Without taking the kernel lock: if the Worker `owner` holds it,
   * poison it (the Worker died inside kernel code). Returns whether it did;
   * always false for kernels without direct entries.
   */
  readonly directPoisonIfHolder: (owner: number) => boolean;
  /**
   * Install how a kernel lock holder's owner id is named when taking the
   * lock traps because a Worker died holding it (the process and thread).
   */
  readonly setDirectLockHolderName: (name: (owner: number) => string | undefined) => void;
}

// Package-private authority used by kernel-worker.ts. It is intentionally not
// re-exported from the host package entry point.
const wasmPosixKernelRuntimeAccess =
  new WeakMap<WasmPosixKernel, WasmPosixKernelRuntimeAccess>();

/** @internal Dedicated-worker access; never return this from a public API. */
export function getWasmPosixKernelRuntimeAccess(
  kernel: WasmPosixKernel,
): WasmPosixKernelRuntimeAccess {
  const access = wasmPosixKernelRuntimeAccess.get(kernel) as WasmPosixKernelRuntimeAccess | undefined;
  if (access === undefined) {
    throw new Error("unknown WasmPosixKernel runtime");
  }
  return access;
}

const wasmPosixKernelTestCapability = {};

interface WasmPosixKernelTestHarnessOptions {
  readonly config?: KernelConfig;
  readonly io?: PlatformIO;
  readonly callbacks?: KernelCallbacks;
  readonly instance?: WebAssembly.Instance | null;
  readonly memory?: WebAssembly.Memory | null;
  readonly pointerWidth?: 4 | 8;
  readonly initialized?: boolean;
}

interface WasmPosixKernelTestAuthority {
  buildImportObject(memory: WebAssembly.Memory): WebAssembly.Imports;
}

type WasmPosixKernelTestHarness = WasmPosixKernel & {
  readonly testAuthority: WasmPosixKernelTestAuthority;
};

/**
 * @internal Build a real private-branded wrapper for focused host unit tests.
 *
 * WHY: scratch tests need deterministic fake Wasm exports, but an
 * `Object.create(WasmPosixKernel.prototype)` double has no JavaScript private
 * field brand. The unexported capability keeps this construction path out of
 * supported package entry points and prevents reflective callers from
 * replacing a live generation's Instance or Memory after construction.
 */
export function createWasmPosixKernelTestHarness(
  options: WasmPosixKernelTestHarnessOptions,
): WasmPosixKernelTestHarness {
  return Reflect.construct(
    WasmPosixKernel,
    [
      options.config ?? ({} as KernelConfig),
      options.io ?? ({} as PlatformIO),
      options.callbacks,
      wasmPosixKernelTestCapability,
      options,
    ],
  ) as WasmPosixKernelTestHarness;
}

/** Reconstruct an unsigned 64-bit value from two 32-bit words (both treated as
 * unsigned). Used for rootfs `blob_id`/`offset`, which are never negative. */
function u64FromWords(lo: number, hi: number): bigint {
  return (BigInt(hi >>> 0) << 32n)
    | BigInt(lo >>> 0);
}

function bufferSourceToArrayBuffer(source: BufferSource): ArrayBuffer {
  const view = ArrayBuffer.isView(source)
    ? new Uint8Array(source.buffer, source.byteOffset, source.byteLength)
    : new Uint8Array(source);
  return Uint8Array.from(view).buffer;
}


/** A KMS display size in pixels: the size a presenter draws at, or the
 *  connector's preferred mode as the kernel derived it. */
export interface KmsDisplaySize {
  width: number;
  height: number;
}

/** A display reported as a reference grid (CSS pixels over the image's
 *  scale) rather than device pixels, with the image's declared maximum
 *  mode. See `MachineHost.kmsSetDisplaySize`. */
export interface KmsDisplayGrid {
  maximum?: { width: number; height: number };
}

/** What a display report resolves with: the connector's preferred mode as
 *  the kernel derived it, and the size presenters draw at (absent until a
 *  visible size has been reported). */
export interface KmsDisplayReportResult {
  mode: KmsDisplaySize;
  display?: KmsDisplaySize;
}

export interface KernelCallbacks {
  /** `publish` is false for a port that belongs to the machine's session. */
  /** Who carries a connection that did not begin in the machine, or nothing if
   * `handle` is none. */
  acceptedStreams?: (handle: number) => NetworkStreams | undefined;
  /** Whether programs listen on a port, and the address of the computer on
   * which it is to be open, if any. `pid` is one of them. */
  onNetPort?: (port: number, listening: boolean, address: string | undefined, pid: number) => void;
  /** Hand a frame to a link of the session. `false` if the link is full. */
  onLinkSend?: (link: number, kind: number, frame: Uint8Array) => boolean;
  onLinkClose?: (link: number, reason: string) => void;
  /** Packed IPv4 source in network byte order, or a negative errno. */
  onUdpSourceAddress?: (destination: [number, number, number, number]) => number;
  onUdpBind?: (handle: number, addr: [number, number, number, number], port: number) => number;
  onUdpUnbind?: (handle: number) => number;
  onStdout?: (data: Uint8Array) => void;
  onStderr?: (data: Uint8Array) => void;
  /**
   * Resolve the wasm `Memory` for `pid`, the source of process-copy and
   * wait-completion imports when `getProcessAddressSpace` is absent.
   * Returning `undefined` means "the process is gone".
   */
  getProcessMemory?: (pid: number) => WebAssembly.Memory | undefined;
  /** Exact current source for process-copy and wait-completion imports. Native
   * Memory keeps its direct-copy/comparison path; virtual roots use checked
   * operations. An absent explicit source never falls back to getProcessMemory.
   * This alone does not enable grouped launch or adapt graphics consumers.
   */
  getProcessAddressSpace?: (pid: number) => ProcessAddressSpace | WebAssembly.Memory | undefined;
  /** Make a process's memory reach `end`. Returns its size from before, or a
   * negated errno. */
  growProcessMemory?: (pid: number, end: number) => number;
  /**
   * The mutation epoch of `pid`'s memory while the process is provably
   * quiescent (every thread parked in a syscall, no vfork child borrowing
   * the memory), or a negative value. Backs `host_proc_quiescent_epoch`;
   * see `CleanStamp` in crates/runtime-core/src/memory.rs. Omitted, the
   * kernel never treats a process as quiescent and compares every mapping.
   */
  getProcessQuiescentEpoch?: (pid: number) => bigint;
  /**
   * The host wrote `pid`'s memory on the kernel's behalf, or released guest
   * code onto it outside the kernel worker's own completion path. The
   * embedder must change the process's mutation epoch.
   */
  onProcessMemoryChanged?: (pid: number) => void;
  /** A host-runtime failure the guest cannot observe through a syscall,
   * delivered as a host_diagnostic message by the worker entry. */
  onHostDiagnostic?: (diagnostic: HostDiagnostic) => void;
  /** A host-internal fault that leaves host state no longer matching the
   * kernel's (a lost final writeback, a DRI/GL release the host could not
   * finish, a native GL deletion or restoration a live renderer refused).
   * The kernel worker makes this its kernel-fatal shutdown; the reporting
   * code then throws the same error. */
  onHostFault?: (fault: Error) => void;
  /**
   * Observe a persistent kernel-realm wrapper of process Memory for weak
   * retirement telemetry. This callback must not retain either argument.
   */
  onProcessMemoryTarget?: (
    memory: WebAssembly.Memory,
    target: object,
  ) => void;
  /**
   * The kernel's kgpu outbox went from empty to non-empty
   * (`host_kgpu_kick`). Called synchronously from inside the kernel entry
   * that queued the record, so it must not re-enter the kernel: it only
   * schedules a later entry that drains the outbox until it is empty.
   */
  onKgpuKick?: () => void;
}

/** What the kernel's `host_disk_*` imports reach that ask for a file by name. */
export interface DiskHost {
  files: DiskFiles;
  note(text: string): void;
  /** `left` is a `DISK_STORAGE_*`. */
  storage(left: number): void;
  /** `reason` says why it did not end well. */
  done(operation: number, how: number, detail: number, reason: string): void;
}

export class WasmPosixKernel {
  private config: KernelConfig;
  private io: PlatformIO;
  /** The kernel calls these only below a mount the host published. */
  get #files(): HostFiles {
    return this.io as HostFiles;
  }
  private callbacks: KernelCallbacks;
  #instance: WebAssembly.Instance | null = null;
  #module: WebAssembly.Module | null = null;
  #directTls: { size: number; align: number } | null = null;
  #directGrowGate: number | null = null;
  #directPoisonIfHolder: ((owner: number) => number) | null = null;
  #directLockHolder: (() => number) | null = null;
  #directLockHolderName: ((owner: number) => string | undefined) | null = null;
  #directImports: ImportSignature[] | null = null;
  #directSettle: (() => void) | null = null;
  #memory: WebAssembly.Memory | null = null;
  readonly #kernelEntryGate = new KernelEntryGate();

  /** Why taking the kernel lock trapped, naming the holder that died. */
  #directLockEntryFailure(): string {
    const holder = (this.#directLockHolder?.() ?? 0) >>> 0;
    const who = holder > 1
      ? this.#directLockHolderName?.(holder) ?? `the Worker with owner id ${holder}`
      : undefined;
    return who === undefined
      ? "taking the kernel lock trapped"
      : `the kernel lock is poisoned: ${who} trapped or ended while holding it inside a direct syscall; `
        + "the kernel state it was changing is unknown";
  }
  #kernelPtrWidth: 4 | 8 = 4;
  /**
   * One wrapper owns exactly one kernel Wasm generation.
   *
   * WHY: allocator-owned scratch regions retain the instance, Memory, pointer,
   * and capacity that created them. Replacing only `instance`/`memory` would
   * leave those regions authorized against the old generation. Rejecting a
   * second initialization before it mutates any state keeps that lifetime
   * invariant structural instead of relying on every cached region being
   * remembered during a future reinitialization.
   */
  #initializationState:
    | "uninitialized"
    | "initializing"
    | "initialized" = "uninitialized";
  /**
   * The host half of deferred-resource resolution and the scratch store the
   * kernel keeps resolved bytes in (`host_resolve_*`, `host_resolved_store_*`).
   * Installed by the worker at boot; until then the imports report ENOSYS, so
   * the seam is truthfully unbacked.
   */
  #rootfsResolution: RootfsResolution | undefined = undefined;
  #resolvedStore: ResolvedStore | undefined = undefined;
  #kernelWake: ((events: number) => void) | undefined = undefined;
  #kernelAlarm: ((milliseconds: number) => void) | undefined = undefined;
  #rootfsExportLazyResolver: ((uri: string) => URL) | undefined;
  /**
   * Kandelo exchange input bytes, by source id. Fills `dest` from `offset`
   * and returns the count, `-EAGAIN` while the bytes are being fetched from
   * the side that offered the source, or another negative errno. Until the
   * worker installs one, a read is `EIO`: no source was ever offered.
   */
  #exchangeSourceProvider:
    | ((source: bigint, offset: bigint, dest: Uint8Array) => number)
    | undefined = undefined;
  readonly #groupMemoryResources = new GroupMemoryResources();
  #groupMemoryWoken: ((resource: bigint, token: bigint) => void) | undefined;
  #groupMemoryDropped: ((resource: bigint, bytes: number) => void) | undefined;
  /**
   * Raw VFS image byte window. The Rust kernel mounts the `/` image itself, so
   * the host never builds or encodes a tree. The host resolves no
   * names here: there is exactly one image, so the provider takes only an
   * offset. Until set, `host_image_read` reports ENOSYS, so
   * `kernel_start` fails rather than reading anything.
   */
  #rootfsImageProvider:
    | ((offset: bigint, dest: Uint8Array) => number)
    | undefined = undefined;
  #disk: DiskHost | null = null;
  /** Files behind the `host_disk_*` calls that name one by number. */
  readonly openFiles = new OpenFiles();
  #reportedStorageReadFailure = false;
  #reportedStorageSpaceFailure = false;
  /** Where bytes for the kernel are first, so that each read need not allocate. */
  #staging = new Uint8Array(0);
  /** Files of the host, and programs that the machine's owner gave as bytes. */
  readonly hostFiles = new HostFileImports((stream, bytes) => this.#print(stream, bytes));
  /**
   * Live `/dev/fb0` mappings the kernel has reported via
   * `host_bind_framebuffer`. Renderers (canvas in browser, no-op in
   * Node) read this on each frame.
   */
  readonly framebuffers = new FramebufferRegistry();
  readonly kms = new KmsRegistry();
  /**
   * Merge additional callbacks into the existing set.
   * Existing callbacks not specified in the argument are preserved.
   */
  mergeCallbacks(callbacks: Partial<KernelCallbacks>): void {
    this.callbacks = { ...this.callbacks, ...callbacks };
  }

  /**
   * Run the steps of one DRI/GL release the kernel has already committed.
   * A step that faults leaves host state the kernel can no longer release,
   * so it is a fatal host fault (see DriCleanupFault): latched through
   * onHostFault and thrown with the operation, object, pid and reason. A
   * kernel export failure, or a fault a registry already reported, passes
   * through unchanged.
   */
  private runDriCleanup(pid: number, operation: string, object: string, steps: readonly (() => unknown)[]): void {
    for (const step of steps) {
      try { step(); }
      catch (error) { this.driCleanupFailed(error, pid, operation, object); }
    }
  }

  /** Turn an error caught during a committed DRI/GL release into the fatal
   * host fault described at runDriCleanup. */
  private driCleanupFailed(error: unknown, pid: number, operation: string, object: string): never {
    if (isKernelExportFailure(error) || error instanceof DriCleanupFault) throw error;
    const fault = new DriCleanupFault(operation, pid, object, String((error as Error | null)?.message ?? error), error);
    try { this.callbacks.onHostFault?.(fault); }
    catch (callbackError) { if (isKernelExportFailure(callbackError)) throw callbackError; }
    throw fault;
  }

  #kernelIdentity(value: bigint, label: string): bigint {
    // Wasm i64 imports use signed JS BigInts; preserve unsigned Rust IDs
    // without narrowing through Number or wrapping out-of-range inputs.
    if (typeof value !== "bigint" || value < -0x8000_0000_0000_0000n
        || value > 0xffff_ffff_ffff_ffffn) throw new Error(`Invalid ${label}`);
    const identity = BigInt.asUintN(64, value);
    if (identity === 0n) throw new Error(`Missing ${label}`);
    return identity;
  }

  /**
   * Release every device-side alias owned by one process generation.
   *
   * Normal guest close/unmap paths remain authoritative for device semantics;
   * exec retires address-space aliases while retaining open DRI resources.
   * The exit backstop also releases ownership for traps or forced termination
   * where guest cleanup hooks may never run.
   */
  releaseProcessViews(pid: number, transition: "exit" | "exec" = "exit"): void {
    const operation = `${transition} device-view release`;
    const object = "every framebuffer";
    // This backstop runs exactly when the guest-side release hooks did not:
    // exec, traps, forced termination. The address space is gone either
    // way, so a release that cannot finish is a fatal host fault.
    this.runDriCleanup(pid, operation, object, [
      () => this.framebuffers.unbind(pid),
      () => { if (transition === "exit") this.kms.retirePresenter(pid); },
    ]);
  }

  /**
   * Install the host half of deferred-resource resolution and its store. The
   * worker installs them once, when this kernel instance loads its `/`, so
   * the kernel's resolver starts empty with this store.
   */
  setRootfsResolution(resolution: RootfsResolution, store: ResolvedStore): void {
    this.#rootfsResolution = resolution;
    this.#resolvedStore = store;
  }

  /**
   * Where the kernel's `host_kernel_wake` events go: bit 1, background work
   * is pending; bit 2, something a parked reader waits on settled; bit 4,
   * nothing is left to wait for. `alarm` gets `host_kernel_alarm`'s times. The
   * handlers run inside a kernel call, so they may only record or schedule.
   */
  setKernelWake(
    wake: ((events: number) => void) | undefined,
    alarm: ((milliseconds: number) => void) | undefined,
  ): void {
    this.#kernelWake = wake;
    this.#kernelAlarm = alarm;
  }

  /** Where the end of a wait that `host_group_memory_wait` began goes. */
  setGroupMemoryWoken(woken: (resource: bigint, token: bigint) => void): void {
    this.#groupMemoryWoken = woken;
  }

  setRootfsExportLazyResolver(resolve: (uri: string) => URL): void {
    this.#rootfsExportLazyResolver = resolve;
  }

  setExchangeSourceProvider(
    provider: ((source: bigint, offset: bigint, dest: Uint8Array) => number) | undefined,
  ): void {
    this.#exchangeSourceProvider = provider;
  }

  /** Install the raw VFS image byte window. */
  setRootfsImageProvider(
    provider: (offset: bigint, dest: Uint8Array) => number,
  ): void {
    this.#rootfsImageProvider = provider;
  }

  /**
   * The files behind the kernel's `host_disk_*` imports. `done` runs inside a
   * kernel call, so it may only record.
   */
  setDisk(disk: DiskHost): void {
    this.#disk = disk;
  }

  constructor(
    config: KernelConfig,
    io: PlatformIO,
    callbacks?: KernelCallbacks,
  ) {
    this.config = config;
    this.io = io;
    this.callbacks = callbacks ?? {};
    if (arguments[3] === wasmPosixKernelTestCapability) {
      const testRuntime = arguments[4] as
        | WasmPosixKernelTestHarnessOptions
        | undefined;
      if (testRuntime === undefined) {
        throw new Error("missing WasmPosixKernel test runtime");
      }
      this.#instance = testRuntime.instance ?? null;
      this.#memory = testRuntime.memory ?? null;
      this.#kernelPtrWidth = testRuntime.pointerWidth ?? 4;
      if (
        testRuntime.initialized
          ?? (
            testRuntime.instance !== undefined
            || testRuntime.memory !== undefined
          )
      ) {
        this.#initializationState = "initialized";
      }
    }
    wasmPosixKernelRuntimeAccess.set(this, {
          gate: this.#kernelEntryGate,
          instance: () => this.#instance,
          memory: () => this.#memory,
          groupMemory: (resource: bigint) => this.#groupMemoryResources.memory(resource),
          onGroupMemoryDropped: (listener: (resource: bigint, bytes: number) => void) => { this.#groupMemoryDropped = listener; },
          module: () => this.#module,
          directTls: () => this.#directTls,
          directGrowGate: () => this.#directGrowGate,
          directImports: () => this.#directImports,
          setDirectSettle: (settle: () => void) => { this.#directSettle = settle; },
          directPoisonIfHolder: (owner: number) => this.#directPoisonIfHolder?.(owner) === 1,
          setDirectLockHolderName: (name: (owner: number) => string | undefined) => {
            this.#directLockHolderName = name;
          },
        });
    if (arguments[3] === wasmPosixKernelTestCapability) {
      Object.defineProperty(this, "testAuthority", {
        configurable: false,
        enumerable: false,
        writable: false,
        value: Object.freeze({
          buildImportObject: (memory: WebAssembly.Memory) => this.#buildImportObject(memory),
        } satisfies WasmPosixKernelTestAuthority),
      });
    }
  }

  getKernelPtrWidth(): 4 | 8 {
    return this.#kernelPtrWidth;
  }

  toKernelPtr(value: number | bigint): KernelPointer {
    const numberValue = checkedWasmPointer(
      value,
      this.#kernelPtrWidth,
      "kernel export pointer",
    );
    return this.#kernelPtrWidth === 8 ? BigInt(numberValue) : numberValue;
  }

  /**
   * Losslessly convert one kernel `usize` value for a host API that stores an
   * address, offset, or length as a JavaScript number.
   *
   * WHY: `Number(bigint)` silently rounds above MAX_SAFE_INTEGER and bitwise
   * operators silently discard every bit above bit 31. Device metadata is not
   * scratch, but it still must not alias a different process-memory range.
   */
  #checkedKernelIndex(value: KernelPointer, field: string): number {
    return checkedWasmPointer(value, this.#kernelPtrWidth, field);
  }

  #checkedKernelSpan(
    offsetValue: KernelPointer,
    lengthValue: KernelPointer,
    limit: number,
    field: string,
  ): { offset: number; length: number; end: number } {
    const offset = this.#checkedKernelIndex(offsetValue, `${field} offset`);
    const length = this.#checkedKernelIndex(lengthValue, `${field} length`);
    if (!Number.isSafeInteger(limit) || limit < 0) {
      throw new KernelScratchError(`${field} has an invalid capacity`);
    }
    const end = offset + length;
    if (!Number.isSafeInteger(end) || end < offset || end > limit) {
      throw new KernelScratchError(`${field} exceeds its declared capacity`);
    }
    return { offset, length, end };
  }

  #createKernelMemory(pointerWidth: 4 | 8, initialPages: number): WebAssembly.Memory {
    // The ceiling is a host budget, not a kernel requirement: the kernel Wasm
    // starts at its declared minimum and grows on demand. Engines that charge
    // a declared `maximum` against a reservation pool pass a smaller one.
    const maximumPages = this.config.kernelMaxPages ?? DEFAULT_KERNEL_MAX_PAGES;
    if (!Number.isSafeInteger(maximumPages) || maximumPages < initialPages) {
      throw new Error(
        `invalid kernel maximum pages: ${maximumPages} (the kernel needs ${initialPages})`,
      );
    }
    const memory = pointerWidth === 8
      ? new WebAssembly.Memory({
          initial: BigInt(initialPages),
          maximum: BigInt(maximumPages),
          shared: true,
          address: "i64",
        } as unknown as WebAssembly.MemoryDescriptor)
      : new WebAssembly.Memory({
          // The linker's minimum; the ceiling remains the host budget.
          initial: initialPages,
          maximum: maximumPages,
          shared: true,
        });
    recordComparisonMemoryShape(memory, pointerWidth, true, maximumPages);
    return memory;
  }

  #apiScratchRegion: KernelScratchRegion | null = null;
  private static readonly API_SCRATCH_SIZE = 65536;

  #requireApiScratch(): KernelScratchRegion {
    if (this.#apiScratchRegion) return this.#apiScratchRegion;
    if (!this.#memory) {
      throw new Error("kernel memory is not initialized");
    }
    const allocator = this.#instance?.exports.kernel_alloc_scratch as
      | ((size: number) => KernelPointer)
      | undefined;
    if (!allocator) {
      throw new Error("kernel is missing its scratch allocator");
    }
    this.#apiScratchRegion = allocateKernelScratchRegion(
      this.#memory,
      allocator,
      WasmPosixKernel.API_SCRATCH_SIZE,
      this.#kernelPtrWidth,
      "kernel public API scratch",
      this.#instance!,
    );
    return this.#apiScratchRegion;
  }

  /**
   * Load and instantiate the kernel Wasm module exactly once.
   *
   * @param wasmBytes - The compiled kernel Wasm binary
   */
  async init(wasmBytes: BufferSource): Promise<void> {
    this.#beginInitialization();
    try {
      const { module, pointerWidth, initialPages } =
        await this.#compileKernelModule(wasmBytes);
      this.#kernelPtrWidth = pointerWidth;
      const memory = this.#createKernelMemory(pointerWidth, initialPages);
      this.#memory = memory;
      const importObject = this.#buildImportObject(memory);
      const rawInstance = await WebAssembly.instantiate(module, importObject) as WebAssembly.Instance;
      this.#instance = createKernelEntryGatedInstance(
        rawInstance,
        this.#kernelEntryGate,
      );
      this.#module = module;
      // In-thread kernel (`direct-entry` kernels, the shipped default): every
      // entry from this Worker takes the big kernel lock that process
      // Workers take in their own kernel instances. Recursive for this
      // Worker, so nested export calls inside one ingress are free of
      // self-deadlock. Kernels without the export keep today's behavior.
      const rawExports = rawInstance.exports as Record<string, unknown>;
      if (
        typeof rawExports.kernel_direct_bkl_enter === "function"
        && typeof rawExports.kernel_direct_bkl_exit === "function"
      ) {
        const enter = rawExports.kernel_direct_bkl_enter as () => void;
        const exit = rawExports.kernel_direct_bkl_exit as () => void;
        const owesSettle = rawExports.kernel_direct_owes_settle as () => number;
        const lockHolder = rawExports.kernel_direct_lock_holder;
        if (typeof lockHolder === "function") this.#directLockHolder = lockHolder as () => number;
        let depth = 0;
        this.#kernelEntryGate.setKernelLock({
          enter: () => { enter(); depth++; },
          // A poisoned lock traps in enter (also when this Worker was asleep
          // waiting for it); its word still names the holder that died.
          describeEntryFailure: () => this.#directLockEntryFailure(),
          exit: () => {
            // Last act of an outermost entry, still under the lock.
            if (depth === 1 && this.#directSettle && owesSettle() === 1) this.#directSettle();
            depth--;
            exit();
          },
        });
        // Raw, like the lock's enter and exit: it must run while a dead
        // Worker holds the lock, so it cannot go through a locked entry.
        // It touches only the lock's atomics.
        const poisonIfHolder = rawExports.kernel_direct_poison_if_holder;
        if (typeof poisonIfHolder === "function") {
          this.#directPoisonIfHolder = poisonIfHolder as (owner: number) => number;
        }
        const size = rawExports.__tls_size as WebAssembly.Global | undefined;
        const align = rawExports.__tls_align as WebAssembly.Global | undefined;
        this.#directTls = {
          size: Number(size?.value ?? 0),
          align: Number(align?.value ?? 1),
        };
        this.#directImports = readImportSignatures(bufferSourceToArrayBuffer(wasmBytes));
        const growGate = rawExports.kernel_memory_grow_gate_addr;
        this.#directGrowGate = typeof growGate === "function" ? Number((growGate as () => number | bigint)()) : null;
      }
      this.#initializationState = "initialized";
      this.#publishHostDirectoryRoots();
    } catch (error) {
      this.#abortInitialization(error);
    }
  }

  /**
   * Publish this host's directory anchors to the kernel.
   *
   * The kernel owns the POSIX namespace. To reach a host filesystem at all it
   * needs a directory handle to start from, and only the host can issue one —
   * so this runs once, as soon as there is an instance to call, and hands the
   * kernel one handle per host-backed mount.
   *
   * The payload is self-describing: an 8-byte little-endian handle, 4 bytes
   * that say whether programs may change the mount, then the mount's canonical
   * guest path, then a NUL. Records carry their prefix
   * rather than relying on position because this host sorts its mounts by
   * prefix length and so does not share an index space with the separate
   * prefix list the worker publishes.
   *
   * A host with no host-backed mount publishes nothing, and the kernel then
   * calls none of the directory family — which is every browser host, since
   * the browser has no host-backed mounts beneath the kernel-owned `/`.
   */
  #publishHostDirectoryRoots(): void {
    const exports = this.#instance?.exports as Record<string, unknown> | undefined;
    // A kernel that predates the export simply has no host directory
    // capability, which is a real boundary rather than something to patch.
    if (typeof exports?.kernel_rootfs_set_foreign_mount_roots !== "function") {
      return;
    }
    const roots = this.io.foreignMountRoots?.() ?? [];
    if (roots.length === 0) return;

    const encoder = new TextEncoder();
    const records = roots.map((r) => encoder.encode(r.prefix));
    const total = records.reduce((n, bytes) => n + 12 + bytes.length + 1, 0);
    const payload = new Uint8Array(total);
    const view = new DataView(payload.buffer);
    let offset = 0;
    for (let i = 0; i < roots.length; i++) {
      view.setBigInt64(offset, BigInt(roots[i]!.handle), true);
      view.setUint32(offset + 8, roots[i]!.readOnly ? ST_RDONLY : 0, true);
      offset += 12;
      payload.set(records[i]!, offset);
      offset += records[i]!.length;
      payload[offset] = 0;
      offset += 1;
    }

    const mounted = this.#requireApiScratch().withLease((scratch) => {
      scratch.copyFrom(payload, 0, 0, total);
      return scratch.invokeKernelExport("kernel_rootfs_set_foreign_mount_roots", [
        scratch.exportPointer(0, total),
        total,
      ]);
    });
    if (Number(mounted) !== roots.length) {
      throw new Error("The kernel refused a host mount. Each needs a canonical absolute path of its own, "
        + `outside the kernel's scratch directories: ${roots.map((root) => root.prefix).join(", ")}`);
    }
    const setAttributes = exports.kernel_set_mount_root_attributes as
      ((handle: bigint, mode: number, uid: number, gid: number) => number) | undefined;
    for (const { handle, attributes, prefix } of roots) {
      if (attributes === undefined) continue;
      const result = setAttributes?.(BigInt(handle), attributes.mode, attributes.uid, attributes.gid) ?? -38;
      if (result < 0) throw new Error(`cannot set the mode and owner of ${prefix}: errno ${-result}`);
    }
  }

  #beginInitialization(): void {
    if (this.#initializationState === "initializing") {
      throw new Error("kernel initialization is already in progress");
    }
    if (this.#initializationState === "initialized") {
      throw new Error(
        "kernel is already initialized; create a new WasmPosixKernel " +
          "for a different kernel generation",
      );
    }
    this.#initializationState = "initializing";
  }

  async #compileKernelModule(
    wasmBytes: BufferSource,
  ): Promise<{ module: WebAssembly.Module; pointerWidth: 4 | 8; initialPages: number }> {
    // WHY: view subclasses can spoof public span getters. Memory-import
    // parsing and engine compilation must consume one identical immutable
    // snapshot or imports can normalize every pointer for the wrong Wasm ABI.
    const wasmSnapshot = bufferSourceToArrayBuffer(wasmBytes);
    const limits = readImportedMemoryLimits(wasmSnapshot);
    if (limits === null) throw new Error("kernel Wasm imports no memory");
    const pointerWidth = (limits.flags & 0x04) !== 0 ? 8 : 4;
    const module = await WebAssembly.compile(wasmSnapshot) as WebAssembly.Module;
    return { module, pointerWidth, initialPages: limits.minimum };
  }

  #abortInitialization(error: unknown): never {
    // A failed first attempt has created no usable kernel generation. Clear
    // the partially published import state so callers may retry cleanly.
    this.#instance = null;
    this.#memory = null;
    this.#kernelPtrWidth = 4;
    this.#initializationState = "uninitialized";
    throw error;
  }

  #buildImportObject(memory: WebAssembly.Memory): WebAssembly.Imports {
    const kernel = new LentMemory(memory, this.#kernelPtrWidth);
    return {
      env: {
        memory,
        ...this.hostFiles.imports(kernel, this.#files),
        ...processMemoryImports(kernel, memory, () => this.callbacks),
        ...networkImports(kernel, () => this.io.network, () => this.callbacks),
        ...groupMemoryImports(kernel, this.#groupMemoryResources, {
          dropped: (resource, bytes) => this.#groupMemoryDropped?.(resource, bytes),
          woken: (resource, token) => this.#groupMemoryWoken?.(resource, token),
        }),
        host_debug_log: (ptr: KernelPointer, len: number): void => {
          console.error(kernel.text(ptr, len));
        },
        /** EIO until files were offered. */
        host_exchange_source_read: (
          sourceLo: number, sourceHi: number, offsetLo: number, offsetHi: number, to: KernelPointer, length: number,
        ): number => this.#readInto(kernel, to, length, (bytes) =>
          this.#exchangeSourceProvider?.(u64FromWords(sourceLo, sourceHi), u64FromWords(offsetLo, offsetHi), bytes) ?? -EIO),
        host_resolve_resource: (
          request: number, uriPtr: KernelPointer, uriLen: number,
          sizeLo: number, sizeHi: number, reload: number,
        ): number => {
          const resolution = this.#rootfsResolution;
          if (resolution === undefined) return -ENOSYS;
          try {
            const size = (sizeHi >>> 0) * 2 ** 32 + (sizeLo >>> 0);
            if (!Number.isSafeInteger(size)) return -EOVERFLOW;
            return resolution.resolve(request >>> 0, kernel.text(uriPtr, uriLen), size, reload !== 0);
          } catch {
            return -EIO; // The resolution violated its contract.
          }
        },
        host_resolve_cancel: (request: number): void => {
          try { this.#rootfsResolution?.cancel(request >>> 0); }
          catch (error) { console.error("Deferred resolution cancel failed", error); }
        },
        host_resolution_failed: (uriPtr: KernelPointer, uriLen: number, errno: number): void => {
          const uri = kernel.text(uriPtr, uriLen);
          try { this.#rootfsResolution?.failed(uri, errno >>> 0); }
          catch (error) { console.error("Deferred resolution failure report failed", error); }
          if (errno !== 0) return;
          // WHY: libraries may recover from EIO with missing fonts or data.
          // Native integrity rejection must still be visible to the operator,
          // not remain a successful download followed by silent degradation.
          // The kernel decides what follows (`crate::resolved` in
          // runtime-core): a download that may have come from a host cache is
          // resolved once more bypassing caches, and a refused download that
          // already bypassed them fails the read with EIO.
          const message = `Lazy VFS asset rejected: size or SHA-256 mismatch for ${uri.split(/[?#]/, 1)[0]}; `
            + "a cached download is fetched again bypassing caches, otherwise the read fails with EIO";
          console.error(message);
          try { this.callbacks.onHostDiagnostic?.({ pid: 0, source: "vfs-integrity", message }); }
          catch (error) { console.error("VFS integrity diagnostic reporter failed", error); }
        },
        host_resolved_store_read: (offsetLo: number, offsetHi: number, to: KernelPointer, length: number): number => {
          const store = this.#resolvedStore, offset = u64FromWords(offsetLo, offsetHi);
          if (store === undefined) return -ENOSYS;
          if (offset > BigInt(Number.MAX_SAFE_INTEGER)) return -EOVERFLOW;
          return this.#readInto(kernel, to, length, (bytes) => store.readAt(Number(offset), bytes), "resolved store", offset);
        },
        host_resolved_store_write: (offsetLo: number, offsetHi: number, from: KernelPointer, length: number): number => {
          const store = this.#resolvedStore, offset = u64FromWords(offsetLo, offsetHi);
          if (store === undefined) return -ENOSYS;
          if (offset > BigInt(Number.MAX_SAFE_INTEGER)) return -EOVERFLOW;
          const bytes = kernel.read(from, length);
          if (bytes === undefined) return -EFAULT;
          try {
            const count = store.writeAt(Number(offset), bytes);
            return Number.isSafeInteger(count) && count >= 0 && count <= length ? count : -EIO;
          } catch (error) {
            return this.#persistentWriteErrno("resolved-resource write", error);
          }
        },
        // [RUNTIME-WORKAROUND: JSC-BLOCKED-WAIT-GC-STARVATION] The kernel
        // lock's bounded waits (in-thread kernel) call this when a bound
        // expires; it returns the next bound, or -1 on engines that need none.
        host_heap_safepoint: createHeapSafepointImport(),
        host_kernel_wake: (events: number): void => {
          try { this.#kernelWake?.(events >>> 0); }
          catch (error) { console.error("Kernel wake handler failed", error); }
        },
        host_kernel_alarm: (milliseconds: number): void => {
          try { this.#kernelAlarm?.(milliseconds >>> 0); }
          catch (error) { console.error("Kernel alarm handler failed", error); }
        },
        host_resolve_export_lazy_url: (uri: KernelPointer, uriLength: number, to: KernelPointer, room: number): number => {
          const name = kernel.read(uri, uriLength);
          if (name === undefined || !kernel.holds(to, room)) return -EFAULT;
          let url: URL | undefined;
          try { url = this.#rootfsExportLazyResolver?.(new TextDecoder().decode(name)); }
          catch { return -EOPNOTSUPP; } // The source has no address that works elsewhere.
          if (!url || !["https:", "http:"].includes(url.protocol) || url.username || url.password) return -EOPNOTSUPP;
          const bytes = new TextEncoder().encode(url.href);
          if (bytes.byteLength > room) return -ENAMETOOLONG;
          return kernel.write(to, bytes) ? bytes.byteLength : -EFAULT;
        },
        /** The image that the computer starts with. ENOSYS if there is none. */
        host_image_read: (to: KernelPointer, length: number, offsetLo: number, offsetHi: number): number => {
          const read = this.#rootfsImageProvider, offset = u64FromWords(offsetLo, offsetHi);
          if (read === undefined) return -ENOSYS;
          return this.#readInto(kernel, to, length, (bytes) => read(offset, bytes), "image provider", offset);
        },
        host_disk_open: (request: number, namePtr: KernelPointer, nameLen: number, create: number): void => {
          this.#requireDisk().files.open(request, kernel.text(namePtr, nameLen), create !== 0);
        },
        host_disk_remove: (request: number, namePtr: KernelPointer, nameLen: number): void => {
          this.#requireDisk().files.remove(request, kernel.text(namePtr, nameLen));
        },
        host_disk_list: (request: number): void => {
          this.#requireDisk().files.list(request);
        },
        host_disk_room: (request: number, handle: number, bytes: bigint): void => {
          this.#requireDisk().files.room(request, handle, bytes);
        },
        host_disk_len: (handle: number): bigint => {
          try { return BigInt(this.openFiles.get(handle).len()); }
          catch (error) { return BigInt(this.#diskErrno("read", error)); }
        },
        host_disk_read: (handle: number, offset: bigint, to: KernelPointer, length: number): number => {
          const count = this.#readInto(kernel, to, length, (bytes) => {
            try { this.openFiles.get(handle).readExactAt(offset, bytes); return length; }
            catch (error) {
              this.#reportStorageReadFailure("disk read", offset, length, error);
              return this.#diskErrno("read", error);
            }
          }, "disk", offset);
          return Math.min(count, 0);
        },
        host_disk_write: (handle: number, offset: bigint, from: KernelPointer, length: number): number => {
          const bytes = kernel.read(from, length);
          if (bytes === undefined) return -EFAULT;
          try { this.openFiles.get(handle).writeAllAt(offset, bytes); return 0; }
          catch (error) { return this.#diskErrno("write", error); }
        },
        host_disk_flush: (handle: number): number => {
          try { this.openFiles.get(handle).flush(); return 0; }
          catch (error) { return this.#diskErrno("flush", error); }
        },
        host_disk_truncate: (handle: number, length: bigint): number => {
          try { this.openFiles.get(handle).truncate(length); return 0; }
          catch (error) { return this.#diskErrno("truncate", error); }
        },
        host_disk_close: (handle: number): void => {
          // The storage close ledger remembers a file that did not close.
          try { this.openFiles.release(handle).close(); }
          catch (error) { console.error("A disk file could not be closed", error); }
        },
        host_disk_flush_names: (): number => {
          try { this.#requireDisk().files.flushNames(); return 0; }
          catch (error) { return this.#diskErrno("flush", error); }
        },
        host_disk_note: (textPtr: KernelPointer, textLen: number): void => {
          const text = kernel.text(textPtr, textLen);
          try { this.#requireDisk().note(text); }
          catch (error) { console.error("A disk message could not be delivered", text, error); }
        },
        host_disk_storage: (left: number): void => {
          try { this.#requireDisk().storage(left); }
          catch (error) { console.error("A report about storage could not be delivered", error); }
        },
        host_disk_done: (operation: number, how: number, detail: number, textPtr: KernelPointer, textLen: number): void => {
          this.#requireDisk().done(operation, how, detail, kernel.text(textPtr, textLen));
        },
        host_clock_gettime: (clock: number, seconds: KernelPointer, nanoseconds: KernelPointer): number => {
          try {
            const { sec, nsec } = this.io.clockGettime(clock);
            const number = (value: number): Uint8Array => new Uint8Array(BigInt64Array.of(BigInt(value)).buffer);
            return kernel.write(seconds, number(sec)) && kernel.write(nanoseconds, number(nsec)) ? 0 : -EFAULT;
          } catch (error) {
            return negErrno(error);
          }
        },
        host_monotonic_ns: (): number => {
          try {
            const { sec, nsec } = this.io.clockGettime(1);
            return sec * 1e9 + nsec;
          } catch {
            return -1;
          }
        },
        host_machine_usage: (figuresPtr: KernelPointer): number => {
          const usage = this.config.machineUsage?.();
          if (usage === undefined) return -ENOSYS;
          const figures = Float64Array.of(usage.totalRam, usage.freeRam, ...usage.loads);
          return kernel.write(figuresPtr, new Uint8Array(figures.buffer)) ? 0 : -EFAULT;
        },
        /** Gives as much as it can at once, and the kernel asks for the rest. */
        host_getrandom: (to: KernelPointer, length: number): number => {
          if (!kernel.holds(to, length)) return -EFAULT;
          if (length === 0) return 0;
          // Nothing weaker takes its place.
          if (typeof globalThis.crypto?.getRandomValues !== "function") return -ENOSYS;
          const random = new Uint8Array(Math.min(length, 65_536));
          try { globalThis.crypto.getRandomValues(random); } catch (error) { return negErrno(error); }
          return kernel.write(to, random) ? random.length : -EFAULT;
        },
        // /dev/fb0 hooks: the kernel notifies the host when a process
        // maps or unmaps the framebuffer. The registry is purely
        // metadata; whether anything renders is the consuming app's
        // choice (canvas in browser, no-op in Node tests).
        host_bind_framebuffer: (
          pid: number, addr: KernelPointer, len: KernelPointer,
          w: number, h: number, stride: number, fmt: number,
        ): void => {
          const binding = this.#checkedKernelSpan(
            addr,
            len,
            Number.MAX_SAFE_INTEGER,
            "host_bind_framebuffer process range",
          );
          this.framebuffers.bind({
            pid,
            addr: binding.offset,
            len: binding.length,
            w,
            h,
            stride,
            // Only BGRA32 is defined today (fmt=0). If we ever add
            // formats we'll branch on the tag here.
            fmt: fmt === 0 ? "BGRA32" : "BGRA32",
          });
        },
        host_unbind_framebuffer: (pid: number): void => {
          this.framebuffers.unbind(pid);
        },
        host_fb_write: (
          pid: number,
          offset: KernelPointer,
          srcPtr: KernelPointer,
          len: KernelPointer,
        ): void => {
          this.framebuffers.fbWrite(
            pid,
            this.#checkedKernelIndex(offset, "host_fb_write offset"),
            kernel.read(srcPtr, len)!,
          );
        },
        host_kms_set_master: (pid: number, fileId: bigint, leaseId: bigint): void => {
          this.kms.setMaster(pid, this.#kernelIdentity(fileId, "DRM file identity"),
            this.#kernelIdentity(leaseId, "DRM master grant identity"));
        },
        host_kms_drop_master: (pid: number, fileId: bigint, leaseId: bigint): number => {
          // The kernel never issues identity 0 or one outside u64, so such a
          // release is a broken host/kernel contract and fatal. dropMaster's
          // false means the host already holds a newer grant, so this one is
          // retired either way.
          this.runDriCleanup(pid, "kms_drop_master", `master grant ${leaseId} (file ${fileId})`, [() => {
            this.kms.dropMaster(this.#kernelIdentity(fileId, "DRM release file identity"),
              this.#kernelIdentity(leaseId, "DRM release grant identity"));
          }]);
          return DRI_CLEANUP_COMPLETE;
        },
        host_kgpu_kick: (): void => {
          this.callbacks.onKgpuKick?.();
        },
      },
    };
  }

  /** Current kernel-memory size without exposing its mutable backing buffer. */
  getMemoryPageCount(): number | null {
    return this.#memory === null
      ? null
      : this.#memory.buffer.byteLength / 65536;
  }

  /**
   * Have `read` fill bytes for the kernel, and return how many it filled or the
   * errno with which it failed. It gets bytes of the host: nothing outside sees
   * the kernel's memory.
   */
  #readInto(
    kernel: LentMemory, to: KernelPointer, length: number, read: (bytes: Uint8Array) => number,
    source?: string, offset = 0n,
  ): number {
    if (!kernel.holds(to, length)) return -EFAULT;
    let bytes: Uint8Array;
    try {
      if (this.#staging.byteLength < length) this.#staging = new Uint8Array(Math.max(length, STAGING_BYTES));
      bytes = this.#staging.subarray(0, length);
      // One that is larger is not kept.
      if (length > STAGING_BYTES) this.#staging = new Uint8Array(0);
    } catch (error) {
      this.#reportStorageReadFailure(`${source} staging allocation`, offset, length, error);
      return -ENOMEM;
    }
    let count: number;
    try {
      count = read(bytes);
    } catch (error) {
      if (source !== undefined) this.#reportStorageReadFailure(source, offset, length, error);
      return -EIO;
    }
    if (count < 0) return count;
    // Also if the source gave the bytes away.
    if (!Number.isSafeInteger(count) || count > bytes.byteLength) return -EIO;
    return kernel.write(to, bytes.subarray(0, count)) ? count : -EFAULT;
  }

  /** What the kernel writes to the host's own output. */
  #print(stream: 1 | 2, bytes: Uint8Array): void {
    const { onStdout, onStderr } = this.callbacks;
    const listener = stream === 1 ? onStdout : onStderr;
    const native = typeof process === "undefined" ? undefined : stream === 1 ? process.stdout : process.stderr;
    if (listener) listener(bytes);
    else if (native) native.write(bytes);
    else console[stream === 1 ? "log" : "error"](new TextDecoder().decode(bytes));
  }

  #persistentWriteErrno(operation: string, error: unknown): number {
    const status = negErrno(error);
    if (status === -ERRNO.ENOSPC && !this.#reportedStorageSpaceFailure) {
      this.#reportedStorageSpaceFailure = true;
      const message = `Host storage refused a filesystem ${operation} because its available space or quota was exhausted.`;
      try {
        if (this.callbacks.onHostDiagnostic) this.callbacks.onHostDiagnostic({ pid: 0, source: "storage-capacity", message });
        else console.warn(message);
      } catch { /* Keep the original storage errno if a diagnostic sink fails. */ }
    }
    return status;
  }

  #requireDisk(): DiskHost {
    if (this.#disk === null) throw new Error("the kernel has no saved computer");
    return this.#disk;
  }

  /** The kernel gets an errno. What happened stays with the files, for people. */
  #diskErrno(operation: string, error: unknown): number {
    this.openFiles.failure = error;
    return operation === "read" ? negErrno(error) : this.#persistentWriteErrno(operation, error);
  }

  #reportStorageReadFailure(stage: string, offset: bigint, capacity: number, error: unknown): void {
    if (this.#reportedStorageReadFailure) return;
    this.#reportedStorageReadFailure = true;
    try {
      console.warn(`[Kernel storage read] ${stage} failed at byte ${offset} for ${capacity} bytes: ${String(error).slice(0, 2000)}`);
    } catch {}
  }
}
