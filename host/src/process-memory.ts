import { keepReachable } from "./keep-reachable";
import { recordComparisonMemoryShape } from "./process-snapshot-comparator";
import type { ProgramBytes } from "./program-bytes";
import {
  CH_TOTAL_SIZE,
  DEFAULT_MAX_PAGES,
  extractThreadSlotDeclaration,
  WASM_PAGE_SIZE,
} from "./constants";
import {
  PROCESS_MEMORY_DEFAULT_INITIAL_PAGES,
  PROCESS_MEMORY_DEFAULT_THREAD_SLOTS,
  PROCESS_MEMORY_FALLBACK_BRK_BASE,
  PROCESS_MEMORY_FORK_SAVE_BUFFER_SIZE,
  PROCESS_MEMORY_FORK_SAVE_CONTROL_PREFIX_SIZE,
  PROCESS_MEMORY_LEGACY_MMAP_BASE,
  PROCESS_MEMORY_MAIN_CHANNEL_PRIMARY_PAGE,
  PROCESS_MEMORY_PAGES_PER_THREAD_SLOT,
  PROCESS_MEMORY_THREAD_SLOT_CHANNEL_PRIMARY_PAGE,
  PROCESS_MEMORY_THREAD_SLOTS_USE_HOST_DEFAULT,
} from "./generated/abi";

/** Legacy Kernel MemoryManager::MMAP_BASE. Compact hosts override this per process. */
export const PROCESS_MMAP_BASE = PROCESS_MEMORY_LEGACY_MMAP_BASE;
export const PROCESS_MMAP_BASE_PAGE = PROCESS_MMAP_BASE / WASM_PAGE_SIZE;

/** Kernel MemoryManager::INITIAL_BRK fallback for binaries without __heap_base. */
export const PROCESS_FALLBACK_BRK_BASE = PROCESS_MEMORY_FALLBACK_BRK_BASE;

/** @deprecated brk and mmap are now coordinated by the kernel allocator. */
export const DEFAULT_BRK_RESERVE_PAGES = 256; // 16 MiB

export const DEFAULT_PROCESS_INITIAL_PAGES = PROCESS_MEMORY_DEFAULT_INITIAL_PAGES;
export const DEFAULT_PROCESS_THREAD_SLOTS = PROCESS_MEMORY_DEFAULT_THREAD_SLOTS;
export const PROCESS_THREAD_SLOTS_USE_HOST_DEFAULT =
  PROCESS_MEMORY_THREAD_SLOTS_USE_HOST_DEFAULT;
export const FORK_SAVE_BUFFER_SIZE = PROCESS_MEMORY_FORK_SAVE_BUFFER_SIZE;
export const FORK_SAVE_CONTROL_PREFIX_SIZE = PROCESS_MEMORY_FORK_SAVE_CONTROL_PREFIX_SIZE;
export const CHANNEL_PAGES = Math.ceil(CH_TOTAL_SIZE / WASM_PAGE_SIZE);

export interface ProcessMemoryLayout {
  /** Initial WebAssembly.Memory pages required before user code starts. */
  initialPages: number;
  /** Maximum pages configured for this process. */
  maximumPages: number;
  /** First byte of host-owned control memory after linker-owned data. */
  controlBase: number;
  /** First guest-managed byte after the host-owned control slab. */
  controlEnd: number;
  /** Main thread syscall channel byte offset. */
  channelOffset: number;
  /** Page containing the main thread syscall channel header. */
  channelPage: number;
  /** Initial program break after host-owned control pages. */
  brkBase: number;
  /** Lower bound for automatic mmap allocation. */
  mmapBase: number;
  /** Highest brk address permitted; legacy compatibility field. */
  brkLimit: number;
  /** Highest mmap address permitted by the process memory maximum. */
  maxAddr: number;
  /** First page after the main control area; dynamic pthread slots may start here. */
  firstThreadSlotPage: number;
  /** @deprecated Use firstThreadSlotPage or per-slot channel offsets. */
  firstThreadBasePage: number;
  /** Exclusive page limit for preallocated thread allocations. */
  threadArenaEndPage: number;
  /** Maximum concurrent pthread slots for this process. */
  threadSlotCount: number;
}

export interface ProcessMemoryLayoutOptions {
  maxPages?: number;
  ptrWidth: 4 | 8;
  programBytes?: ProgramBytes;
  heapBase?: bigint | number | null;
  minPages?: number;
  /** Host default used when the process-wasm declaration is -1 or absent. */
  defaultThreadSlots?: number;
  /** Explicit exact pthread slot count; bypasses the process-wasm declaration. */
  threadSlots?: number;
  /** Preallocate the full pthread control slab. Defaults to dynamic slots. */
  preallocateThreadSlots?: boolean;
  /** @deprecated brk and mmap are coordinated by the kernel allocator. */
  brkReservePages?: number;
}

function readULEB(buf: Uint8Array, off: number): [bigint, number] {
  let result = 0n;
  let shift = 0n;
  let pos = off;
  for (;;) {
    if (pos >= buf.length) throw new Error("truncated wasm LEB128");
    const byte = buf[pos++];
    result |= BigInt(byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) break;
    shift += 7n;
  }
  return [result, pos - off];
}

function ulebNumber(buf: Uint8Array, off: number): [number, number] {
  const [value, len] = readULEB(buf, off);
  if (value > BigInt(Number.MAX_SAFE_INTEGER)) {
    throw new Error(`wasm LEB128 value exceeds JS safe integer: ${value}`);
  }
  return [Number(value), len];
}

function skipLimits(buf: Uint8Array, off: number): number {
  const [flags, flagsLen] = ulebNumber(buf, off);
  let pos = off + flagsLen;
  const [, minLen] = readULEB(buf, pos);
  pos += minLen;
  if ((flags & 0x01) !== 0) {
    const [, maxLen] = readULEB(buf, pos);
    pos += maxLen;
  }
  return pos;
}

/**
 * Return the imported memory's minimum page count, or null when the binary has
 * no memory import. Supports both memory32 and memory64 limit encodings.
 */
export function importedMemoryMinimumPages(wasmBytes: ProgramBytes): number | null {
  const buf = new Uint8Array(wasmBytes);
  if (
    buf.length < 8 ||
    buf[0] !== 0x00 ||
    buf[1] !== 0x61 ||
    buf[2] !== 0x73 ||
    buf[3] !== 0x6d
  ) {
    return null;
  }

  let off = 8;
  while (off < buf.length) {
    const sectionId = buf[off++];
    const [sectionSize, sectionSizeLen] = ulebNumber(buf, off);
    off += sectionSizeLen;
    const sectionEnd = off + sectionSize;

    if (sectionId !== 2) {
      off = sectionEnd;
      continue;
    }

    const [importCount, importCountLen] = ulebNumber(buf, off);
    off += importCountLen;
    for (let i = 0; i < importCount; i++) {
      const [moduleLen, moduleLenBytes] = ulebNumber(buf, off);
      off += moduleLenBytes + moduleLen;
      const [nameLen, nameLenBytes] = ulebNumber(buf, off);
      off += nameLenBytes + nameLen;
      const kind = buf[off++];

      if (kind === 0x00) {
        const [, typeLen] = ulebNumber(buf, off);
        off += typeLen;
      } else if (kind === 0x01) {
        off += 1; // elemtype
        off = skipLimits(buf, off);
      } else if (kind === 0x02) {
        const [, flagsLen] = ulebNumber(buf, off);
        off += flagsLen;
        const [minPages] = ulebNumber(buf, off);
        return minPages;
      } else if (kind === 0x03) {
        off += 2; // valtype + mutability
      } else if (kind === 0x04) {
        off += 1; // tag attribute
        const [, typeLen] = ulebNumber(buf, off);
        off += typeLen;
      } else {
        return null;
      }
    }
    return null;
  }

  return null;
}

function pageAlignUp(bytes: number): number {
  return Math.ceil(bytes / WASM_PAGE_SIZE) * WASM_PAGE_SIZE;
}

function heapBaseToNumber(heapBase: bigint | number | null | undefined): number | null {
  if (heapBase == null) return null;
  if (typeof heapBase === "bigint") {
    if (heapBase > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new Error(`heap base exceeds JS safe integer: ${heapBase}`);
    }
    return Number(heapBase);
  }
  return heapBase;
}

function validateThreadSlotCount(threadSlotCount: number, label: string): number {
  if (!Number.isInteger(threadSlotCount) || threadSlotCount < 0) {
    throw new Error(`invalid ${label}: ${threadSlotCount}`);
  }
  return threadSlotCount;
}

export function resolveProcessThreadSlotCount(
  programBytes: ProgramBytes | undefined,
  hostDefaultThreadSlots: number = DEFAULT_PROCESS_THREAD_SLOTS,
): number {
  validateThreadSlotCount(hostDefaultThreadSlots, "host default thread slot count");

  const declared = programBytes ? extractThreadSlotDeclaration(programBytes) : null;
  if (declared === null || declared === PROCESS_THREAD_SLOTS_USE_HOST_DEFAULT) {
    return hostDefaultThreadSlots;
  }
  if (!Number.isInteger(declared) || declared < PROCESS_THREAD_SLOTS_USE_HOST_DEFAULT) {
    throw new Error(`invalid process thread slot declaration: ${declared}`);
  }
  return validateThreadSlotCount(declared, "process thread slot declaration");
}

/** A valid executable cannot fit its control layout in the admitted ceiling. */
export class ProcessMemoryLayoutCapacityError extends RangeError {}

export function computeProcessMemoryLayout(
  options: ProcessMemoryLayoutOptions,
): ProcessMemoryLayout {
  const maximumPages = options.maxPages ?? DEFAULT_MAX_PAGES;
  if (!Number.isInteger(maximumPages) || maximumPages <= CHANNEL_PAGES) {
    throw new Error(`invalid process maximum pages: ${maximumPages}`);
  }

  const importedMinPages = options.programBytes
    ? importedMemoryMinimumPages(options.programBytes) ?? 0
    : 0;
  const minPages = Math.max(
    DEFAULT_PROCESS_INITIAL_PAGES,
    options.minPages ?? 0,
    importedMinPages,
  );

  const heapBase = heapBaseToNumber(options.heapBase);
  const firstFreeByte = Math.max(
    heapBase ?? PROCESS_FALLBACK_BRK_BASE,
    minPages * WASM_PAGE_SIZE,
  );
  const controlBase = pageAlignUp(firstFreeByte);
  const controlBasePage = controlBase / WASM_PAGE_SIZE;

  const threadSlotCount = options.threadSlots !== undefined
    ? validateThreadSlotCount(options.threadSlots, "process thread slot count")
    : resolveProcessThreadSlotCount(options.programBytes, options.defaultThreadSlots);

  // Main thread layout:
  //   controlBasePage   - main fork-save/scratch page
  //   channelPage       - main syscall channel primary page
  //   channelPage+1     - main syscall channel spill page
  //
  // Pthread slots are addressed with positive offsets from slot start:
  //   slot+0            - TLS/control page
  //   slot+1            - per-thread fork-save/scratch page
  //   slot+2            - syscall channel primary page
  //   slot+3            - syscall channel spill page
  const channelPage = controlBasePage + PROCESS_MEMORY_MAIN_CHANNEL_PRIMARY_PAGE;
  const channelOffset = channelPage * WASM_PAGE_SIZE;
  const firstThreadSlotPage = channelPage + CHANNEL_PAGES;
  const firstThreadBasePage =
    firstThreadSlotPage + PROCESS_MEMORY_THREAD_SLOT_CHANNEL_PRIMARY_PAGE;
  const threadArenaEndPage =
    firstThreadSlotPage + (
      options.preallocateThreadSlots ? threadSlotCount * PROCESS_MEMORY_PAGES_PER_THREAD_SLOT : 0
    );

  const initialPages = Math.max(
    minPages,
    threadArenaEndPage,
  );

  if (initialPages > maximumPages) {
    throw new ProcessMemoryLayoutCapacityError(
      `initial pages ${initialPages} exceed process maximum ${maximumPages}`,
    );
  }

  const brkBase = threadArenaEndPage * WASM_PAGE_SIZE;
  const maxAddr = maximumPages * WASM_PAGE_SIZE;

  return {
    initialPages,
    maximumPages,
    controlBase,
    controlEnd: brkBase,
    channelOffset,
    channelPage,
    brkBase,
    mmapBase: brkBase,
    brkLimit: maxAddr,
    maxAddr,
    firstThreadSlotPage,
    firstThreadBasePage,
    threadArenaEndPage,
    threadSlotCount,
  };
}

export function createProcessMemory(
  ptrWidth: 4 | 8,
  layout: ProcessMemoryLayout,
): WebAssembly.Memory {
  const memory = ptrWidth === 8
    ? new WebAssembly.Memory({
        initial: BigInt(layout.initialPages),
        maximum: BigInt(layout.maximumPages),
        shared: true,
        address: "i64",
      } as unknown as WebAssembly.MemoryDescriptor)
    : new WebAssembly.Memory({
        initial: layout.initialPages,
        maximum: layout.maximumPages,
        shared: true,
      });
  recordComparisonMemoryShape(memory, ptrWidth, true, layout.maximumPages);
  return memory;
}

export interface ProcessMemoryAllocationRequest {
  ptrWidth: 4 | 8;
  initialPages: number;
  maximumPages: number;
}

/**
 * How fork copies a parent's address space into the child's new Memory.
 *
 * - `"sparse"` (default) skips each 64 KiB page that is all zero in the
 *   parent. A new Memory is already all zero, so the child sees the same
 *   bytes, but the host does not commit those pages until the child writes
 *   them. A large, mostly empty address space (many php-fpm children, for
 *   example) then holds much less memory. Checking each page costs time: in
 *   one Node benchmark, fork and clone were about 5-7% slower than dense.
 * - `"dense"` writes every byte, as Kandelo did before sparse copying. Fork
 *   is faster, and every page of the child is committed at once. Choose it
 *   when fork latency matters more than memory, such as fork-heavy builds
 *   on Node.
 */
export type ForkAddressSpaceCopy = "sparse" | "dense";

export const DEFAULT_FORK_ADDRESS_SPACE_COPY: ForkAddressSpaceCopy = "sparse";

export interface ProcessMemoryAllocatorOptions {
  /**
   * Optional host allocation boundary. Admission remains owned by this allocator.
   */
  createMemoryAsync?: (
    request: Readonly<ProcessMemoryAllocationRequest>,
  ) => Promise<WebAssembly.Memory>;
  /** Maximum number of simultaneously live process address spaces. */
  maxMemories: number;
  /**
   * Sampled admission budget for live process address spaces.
   *
   * Guest memory.grow is not mediated by JavaScript and can cross this value
   * while processes run. The allocator observes current lengths before the
   * next allocation and rejects that allocation. A hard aggregate growth cap
   * would require reserving each memory's maximum or instrumenting growth.
   */
  maxTotalBytes: number;
  /**
   * Count threshold at which a short-lived retirement backlog pauses later
   * allocations. This is an admission threshold, not a hard backlog cap:
   * already-live address spaces must still be retired, and may overshoot it.
   * Defaults to `RETIREMENT_ADMISSION_MEMORY_THRESHOLD`; tests override it.
   */
  retirementAdmissionMemoryThreshold?: number;
  /** Byte peer of `retirementAdmissionMemoryThreshold`. */
  retirementAdmissionByteThreshold?: number;
  /**
   * Time that each retired allocation counts against the retirement
   * thresholds (default 50 ms). With the count threshold it sets the pace of
   * process-memory turnover. Capacity returns after this interval whether or
   * not FinalizationRegistry has reported the memory collected.
   */
  retirementBackpressureMs?: number;
  /**
   * Bound for numeric-only finalization telemetry. Old records are evicted
   * rather than allowing diagnostic bookkeeping to grow with process churn.
   */
  maxRetirementTelemetryRecords?: number;
  /**
   * Optional diagnostic hook invoked with weak retirement evidence.
   *
   * WHY: JavaScript exposes no portable way to request collection or discard
   * Shared WebAssembly.Memory pages. The hook may create bounded allocation
   * pressure, but correctness and eventual admission must not depend on it.
   */
  retirementPressureHook?: (
    retirement: ProcessMemoryRetirementNotice,
  ) => void;
  /** Fork address-space copy mode (default `"sparse"`). */
  forkCopy?: ForkAddressSpaceCopy;
}

const executionOwnerBrand: unique symbol = Symbol("process memory execution owner");

/** Admission metadata only. This is not an execution hold or a clean ticket. */
export interface ProcessMemoryExecutionOwnerSnapshot {
  readonly admissionEpoch: number;
  readonly pendingReservations: number;
  readonly exposures: number;
  readonly unknown: boolean;
  readonly forced: boolean;
  readonly retired: boolean;
}

/** One opaque identity per allocator record, shared by all of its aliases. */
export interface ProcessMemoryExecutionOwner {
  readonly [executionOwnerBrand]: true;
  snapshot(): Readonly<ProcessMemoryExecutionOwnerSnapshot>;
}

export interface ProcessMemoryWriterReservation {
  readonly id: number;
  readonly owner: ProcessMemoryExecutionOwner;
  /** Consume this exact reservation before its Memory can escape. Keep the lease live. */
  exposeMemory(): WebAssembly.Memory;
  /** Only an unexposed reservation may be cancelled. */
  cancelBeforeExposure(): void;
}

// Deliberately contains no Memory, lease, allocator record, or worker reference.
// A retained public owner handle can retain only this independent metadata.
type ExecutionOwnerState = ProcessMemoryExecutionOwnerSnapshot & {
  admissionEpoch: number;
  pendingReservations: number;
  exposures: number;
  unknown: boolean;
  forced: boolean;
  retired: boolean;
  nextReservationId: number;
  handle: ProcessMemoryExecutionOwner;
};

function advanceExecutionAdmission(state: ExecutionOwnerState): void {
  if (state.admissionEpoch === Number.MAX_SAFE_INTEGER) {
    // Saturation never wraps into a reusable old generation. No caller may
    // interpret these metadata as eligibility, including before saturation.
    state.unknown = true;
  } else {
    state.admissionEpoch += 1;
  }
}

function createExecutionOwner(unknownCreator: boolean): ExecutionOwnerState {
  const state = {
    admissionEpoch: 0,
    pendingReservations: 0,
    exposures: 0,
    unknown: unknownCreator,
    forced: false,
    retired: false,
    nextReservationId: 1,
  } as ExecutionOwnerState;
  state.handle = Object.freeze({
    [executionOwnerBrand]: true as const,
    snapshot: () => Object.freeze({
      admissionEpoch: state.admissionEpoch,
      pendingReservations: state.pendingReservations,
      exposures: state.exposures,
      unknown: state.unknown,
      forced: state.forced,
      retired: state.retired,
    }),
  });
  return state;
}

type WriterReservationState = {
  readonly id: number;
  phase: "reserved" | "exposed" | "cancelled" | "consumed-lease";
};

export interface ProcessMemoryLease {
  readonly memory: WebAssembly.Memory;
  readonly ptrWidth: 4 | 8;
  readonly maximumPages: number;
  readonly executionOwner: ProcessMemoryExecutionOwner;
  /** Reserve admission before handing this lease's Memory to another writer. */
  reserveWriter(): ProcessMemoryWriterReservation;
  /**
   * Retain one additional explicit host ownership token for this exact
   * backing. This does not create a new POSIX address space and must never be
   * used to implement ordinary fork, which requires an independent Memory.
   */
  retainAlias(): ProcessMemoryLease;
  /**
   * Release this alias after its Worker and channel have crossed their exact
   * quiescence fence. The backing retires only after every retained alias is
   * released. Each lease is one ownership token and may be consumed once.
   */
  release(): void;
  /**
   * Drop this host's alias after force-terminating an owner that cannot
   * acknowledge quiescence.
   *
   * A terminated Worker may keep its own Memory alive briefly. If other
   * explicit aliases remain, the allocator remembers this ambiguity and marks
   * the whole backing forced when the final alias is released. New aliases
   * cannot be created after that point.
   */
  releaseAfterForcedTermination(): void;
}

export interface ProcessMemoryRetirementNotice {
  readonly retirementId: number;
  readonly retirementMode: "quiescent" | "forced";
  readonly ptrWidth: 4 | 8;
  readonly maximumPages: number;
  readonly byteLength: number;
  readonly trackedTargets: number;
}

export interface ProcessMemoryRetirementStats {
  readonly observedRetirements: number;
  readonly observedFinalizations: number;
  readonly liveMemories: number;
  /** Number of explicit leases across the live backing records. */
  readonly liveAliases: number;
  readonly liveBytes: number;
  readonly pendingRetirements: number;
  readonly pendingRetiredBytes: number;
  readonly retirementBacklogMemories: number;
  readonly retirementBacklogBytes: number;
  readonly chargedMemories: number;
  readonly chargedBytes: number;
}

const DEFAULT_RETIREMENT_ADMISSION_BYTE_THRESHOLD_CAP =
  256 * 1024 * 1024;

/**
 * Retired process memories that can count against admission at once.
 *
 * WHY: no JavaScript API frees a `WebAssembly.Memory`; its backing goes
 * only when the engine's collector runs. Each retired memory counts for
 * `retirementBackpressureMs` (50 ms), and new process memory waits while 16
 * are counted, so a burst of exits delays the next allocations until the
 * oldest retirements age out. In a Node build workload that kept retired but
 * uncollected memories, and resident memory, near what V8's collector keeps
 * up with; without the gate peak RSS rose by more than a gigabyte. This is
 * a turnover pace, not a process limit and not an estimate of when
 * collection happens. Relying on timing here is a platform shortcoming:
 * docs/browser-support.md#process-memory-reclamation.
 * Evidence: docs/measurements/2026-12-14-process-memory-retirement-admission.md.
 */
export const RETIREMENT_ADMISSION_MEMORY_THRESHOLD = 16;

/**
 * How long a refused process-memory construction keeps retrying while
 * retired memories await collection, and how long it waits between tries
 * when no collection is observed sooner.
 *
 * WHY: an engine refuses construction when live plus uncollected memories
 * reach its limit; WebKit's pool limit is near ordinary process counts. A
 * refusal caused by retired memories clears once the collector runs, which
 * no API can request or report promptly, so the allocator waits for an
 * observed finalization or 50 ms and tries again. On WebKit
 * BrowserProcessMemoryFactory has already retried in the owner realm, which
 * clears refusals that collecting the kernel realm alone can fix. This wait
 * covers the rest: an ended process's Worker keeps its memory reserved until
 * it has drained and been destroyed. 5 s is a deadline, not a guarantee:
 * docs/browser-support.md#process-memory-reclamation.
 */
const ENGINE_REFUSAL_RETRY_DEADLINE_MS = 5_000;
const ENGINE_REFUSAL_RETRY_INTERVAL_MS = 50;

/**
 * Whether a `WebAssembly.Memory` constructor failure is the engine refusing
 * to reserve memory. JavaScriptCore and V8 throw `RangeError`;
 * SpiderMonkey throws the string "out of memory" at its buffer limit.
 */
export function isEngineMemoryRefusal(error: unknown): boolean {
  return error instanceof RangeError
    || (error !== null && typeof error !== "object" && typeof error !== "function");
}

/**
 * Build a coalesced collection-pressure hook for the persistent kernel realm.
 *
 * Engines decide how ordinary ArrayBuffer storage is committed and when
 * unreachable shared Wasm backing is collected; neither behavior is portable.
 * Exactly one bounded pressure buffer remains rooted and is replaced only
 * after a later macrotask, so a burst of exits does not allocate once per
 * process. The real churn harness can set the Node-only measurement control
 * `KANDELO_RECLAIM_PRESSURE_BYTES=0` to retain an explicit negative control.
 *
 * WHY 4 MiB: it was the smallest repeatedly bounded setting tested on
 * Node/V8 and Chromium/V8, and Firefox/SpiderMonkey also descended after its
 * initial peak. The hook was neutral on WebKit/JSC, where exact ownership and
 * whole-worker containment remain the safety mechanism. Preserve the dated
 * cross-engine evidence before changing this default:
 * docs/measurements/2026-07-28-process-memory-retirement-rss.md.
 */
export function createProcessMemoryRetirementPressureHook(
  pressureBytes = 4 * 1024 * 1024,
): (retirement: ProcessMemoryRetirementNotice) => void {
  if (!Number.isSafeInteger(pressureBytes) || pressureBytes < 0) {
    throw new Error(
      `invalid process memory retirement pressure: ${pressureBytes}`,
    );
  }
  let pending = false;
  return (_retirement) => {
    if (pressureBytes === 0 || pending) return;
    pending = true;
    setTimeout(() => {
      // WHY: a bounded ordinary allocation makes native-memory churn visible
      // to current engines. It is only a reclamation nudge; ownership,
      // correctness, and admission never depend on collection timing. The
      // cross-engine size evidence is recorded in
      // docs/measurements/2026-07-28-process-memory-retirement-rss.md.
      // Keep the newest bounded allocation rooted until the next retirement.
      keepReachable("process-memory-retirement-pressure", new ArrayBuffer(pressureBytes));
      pending = false;
    }, 0);
  };
}

export class ProcessMemoryCapacityError extends Error {
  readonly errno = 12; // ENOMEM
  readonly requestedBytes: number;
  readonly chargedBytes: number;
  readonly maxTotalBytes: number;

  constructor(
    message: string,
    requestedBytes: number,
    chargedBytes: number,
    maxTotalBytes: number,
    options?: ErrorOptions,
  ) {
    super(message, options);
    this.name = "ProcessMemoryCapacityError";
    this.requestedBytes = requestedBytes;
    this.chargedBytes = chargedBytes;
    this.maxTotalBytes = maxTotalBytes;
  }
}

/**
 * The engine refused to construct process memory. ENOMEM unless retired
 * memories await collection, in which case the allocator retries.
 */
export class ProcessMemoryEngineRefusalError extends ProcessMemoryCapacityError {
  constructor(
    message: string,
    requestedBytes: number,
    chargedBytes: number,
    maxTotalBytes: number,
    options?: ErrorOptions,
  ) {
    super(message, requestedBytes, chargedBytes, maxTotalBytes, options);
    this.name = "ProcessMemoryEngineRefusalError";
  }
}

export class ProcessMemoryRetirementBacklogError extends Error {
  readonly errno = 11; // EAGAIN
  readonly requestedBytes: number;
  readonly pendingRetiredMemories: number;
  readonly pendingRetiredBytes: number;
  readonly retirementAdmissionMemoryThreshold: number;
  readonly retirementAdmissionByteThreshold: number;

  constructor(
    message: string,
    requestedBytes: number,
    pendingRetiredMemories: number,
    pendingRetiredBytes: number,
    retirementAdmissionMemoryThreshold: number,
    retirementAdmissionByteThreshold: number,
    options?: ErrorOptions,
  ) {
    super(message, options);
    this.name = "ProcessMemoryRetirementBacklogError";
    this.requestedBytes = requestedBytes;
    this.pendingRetiredMemories = pendingRetiredMemories;
    this.pendingRetiredBytes = pendingRetiredBytes;
    this.retirementAdmissionMemoryThreshold =
      retirementAdmissionMemoryThreshold;
    this.retirementAdmissionByteThreshold =
      retirementAdmissionByteThreshold;
  }
}

type ProcessMemoryRecord = {
  allocationId: number;
  executionOwner: ExecutionOwnerState;
  memory: WebAssembly.Memory | undefined;
  ptrWidth: 4 | 8;
  maximumPages: number;
  accountedBytes: number;
  state: "leased" | "retiring";
  activeAliases: number;
  forcedTerminationObserved: boolean;
  retirementMode?: "quiescent" | "forced";
  retirementBackpressureActive: boolean;
  retirementBackpressureTimer?: ReturnType<typeof setTimeout>;
  finalizationObserved: boolean;
  telemetryQueued: boolean;
  pendingTargets: Map<number, object>;
};

class OwnedProcessMemoryLease implements ProcessMemoryLease {
  private ownedMemory: WebAssembly.Memory | undefined;
  private retainOwnedRecord: (() => ProcessMemoryLease) | undefined;
  private consumeOwnedRecord:
    | ((retirementMode: "quiescent" | "forced") => void)
    | undefined;
  private writerReservation: WriterReservationState | undefined;
  readonly executionOwner: ProcessMemoryExecutionOwner;

  constructor(
    memory: WebAssembly.Memory,
    readonly ptrWidth: 4 | 8,
    readonly maximumPages: number,
    private readonly executionState: ExecutionOwnerState,
    retainOwnedRecord: () => ProcessMemoryLease,
    consumeOwnedRecord: (retirementMode: "quiescent" | "forced") => void,
  ) {
    this.executionOwner = executionState.handle;
    this.ownedMemory = memory;
    this.retainOwnedRecord = retainOwnedRecord;
    this.consumeOwnedRecord = consumeOwnedRecord;
  }

  get memory(): WebAssembly.Memory {
    if (!this.ownedMemory) {
      throw new Error("Process memory lease was already consumed");
    }
    // Existing callers retain their behavior, but a bare exposure cannot
    // supply writer coverage for a later optimization. Mark before escape.
    if (!this.executionState.unknown) {
      this.executionState.unknown = true;
      advanceExecutionAdmission(this.executionState);
    }
    return this.ownedMemory;
  }

  reserveWriter(): ProcessMemoryWriterReservation {
    this.requireWriterAdmission();
    if (this.writerReservation) {
      throw new Error("Process memory lease already has a writer reservation");
    }
    const state = this.executionState;
    if (state.nextReservationId >= Number.MAX_SAFE_INTEGER) {
      state.unknown = true;
      advanceExecutionAdmission(state);
      throw new Error("Process memory writer reservation IDs exhausted");
    }
    const reservation: WriterReservationState = {
      id: state.nextReservationId,
      phase: "reserved",
    };
    const result = OwnedProcessMemoryLease.createWriterReservation(
      reservation,
      this.executionOwner,
      new WeakRef(this),
    );
    // Reserve only after all result-object allocations, before any exposure.
    state.nextReservationId += 1;
    advanceExecutionAdmission(state);
    state.pendingReservations += 1;
    this.writerReservation = reservation;
    return result;
  }

  private static createWriterReservation(
    reservation: WriterReservationState,
    owner: ProcessMemoryExecutionOwner,
    lease: WeakRef<OwnedProcessMemoryLease>,
  ): ProcessMemoryWriterReservation {
    // This static activation never captures a live lease, allocator record,
    // or Memory. A retained token is not another Memory ownership lease,
    // even before it is consumed, cancelled, or made stale by lease release.
    const exactLease = (): OwnedProcessMemoryLease => {
      const current = lease.deref();
      if (!current) throw new Error("Process memory lease was already consumed");
      return current;
    };
    return Object.freeze({
      id: reservation.id,
      owner,
      exposeMemory: () => exactLease().exposeReservedWriter(reservation),
      cancelBeforeExposure: () => exactLease().cancelReservedWriter(reservation),
    });
  }

  private requireWriterAdmission(): void {
    if (!this.ownedMemory || this.executionState.retired) {
      throw new Error("Process memory lease was already consumed");
    }
    if (this.executionState.forced) {
      throw new Error("Cannot admit a writer after forced termination");
    }
  }

  private requireReservation(reservation: WriterReservationState): void {
    this.requireWriterAdmission();
    if (reservation.phase !== "reserved" || this.writerReservation !== reservation) {
      throw new Error(`Process memory writer reservation already ${reservation.phase}`);
    }
  }

  private exposeReservedWriter(reservation: WriterReservationState): WebAssembly.Memory {
    this.requireReservation(reservation);
    const state = this.executionState;
    advanceExecutionAdmission(state);
    reservation.phase = "exposed";
    state.pendingReservations -= 1;
    state.exposures += 1;
    this.writerReservation = undefined;
    return this.ownedMemory!;
  }

  private cancelReservedWriter(reservation: WriterReservationState): void {
    this.requireReservation(reservation);
    advanceExecutionAdmission(this.executionState);
    reservation.phase = "cancelled";
    this.executionState.pendingReservations -= 1;
    this.writerReservation = undefined;
  }

  retainAlias(): ProcessMemoryLease {
    if (!this.retainOwnedRecord || !this.ownedMemory) {
      throw new Error("Process memory lease was already consumed");
    }
    return this.retainOwnedRecord();
  }

  release(): void {
    this.consume("quiescent");
  }

  releaseAfterForcedTermination(): void {
    this.consume("forced");
  }

  private consume(retirementMode: "quiescent" | "forced"): void {
    const consumeOwnedRecord = this.consumeOwnedRecord;
    if (!consumeOwnedRecord || !this.ownedMemory) {
      throw new Error("Process memory lease was already consumed");
    }
    consumeOwnedRecord(retirementMode);
    if (this.writerReservation) {
      this.writerReservation.phase = "consumed-lease";
      this.writerReservation = undefined;
      this.executionState.pendingReservations -= 1;
    }
    // WHY: a consumed lease may itself outlive the process record. Sever both
    // strong paths so merely retaining the lease cannot retain the Memory.
    this.ownedMemory = undefined;
    this.retainOwnedRecord = undefined;
    this.consumeOwnedRecord = undefined;
  }
}

/**
 * Session-owned allocator for fresh process Shared WebAssembly.Memory objects.
 *
 * Every allocation is a new POSIX address space. `retainAlias()` is the only
 * deliberate exception: it creates another ownership token for the same
 * backing without charging the address space again. Safe retirement drops the
 * allocator's strong reference only after every exact alias proves that its
 * Worker generation and channel listeners are quiescent. Ambiguous forced
 * termination taints the record until its final release.
 *
 * A bounded FinalizationRegistry ledger records observed Memory/buffer/view
 * wrappers without retaining them. It is telemetry, not ownership authority:
 * callbacks may be arbitrarily late or absent, so capacity never depends on
 * finalization. A short retirement threshold instead paces later
 * allocations after a burst without making a delayed callback a permanent
 * process-creation failure. It does not cap already-live retirements.
 * Finalization only shortens the wait after an engine refuses construction.
 */
export class ProcessMemoryAllocator {
  private readonly records = new Map<number, ProcessMemoryRecord>();
  private readonly recordsByMemory =
    new WeakMap<WebAssembly.Memory, ProcessMemoryRecord>();
  private readonly allocatedMemories = new WeakSet<WebAssembly.Memory>();
  private readonly observedTargets = new WeakMap<
    object,
    { allocationId: number; targetId: number }
  >();
  private readonly retirementRegistry:
    | FinalizationRegistry<{
        allocationId: number;
        targetId: number;
      }>
    | undefined;
  private readonly retirementAdmissionMemoryThreshold: number;
  private readonly retirementAdmissionByteThreshold: number;
  private readonly retirementBackpressureMs: number;
  private readonly forkCopy: ForkAddressSpaceCopy;
  private readonly maxRetirementTelemetryRecords: number;
  private readonly retirementTelemetryOrder: number[] = [];
  private liveMemories = 0;
  private liveBytes = 0;
  private pendingAllocations = 0;
  private pendingAllocationBytes = 0;
  private retirementBacklogMemories = 0;
  private retirementBacklogBytes = 0;
  private retirementTelemetryRecords = 0;
  private readonly retirementBacklogWaiters = new Set<() => void>();
  private readonly collectionWaiters = new Set<() => void>();
  private nextAllocationId = 1;
  private nextTargetId = 1;
  private observedRetirements = 0;
  private observedFinalizations = 0;

  constructor(private readonly options: ProcessMemoryAllocatorOptions) {
    if (
      !Number.isSafeInteger(options.maxMemories)
      || options.maxMemories <= 0
    ) {
      throw new Error(
        `invalid process memory count budget: ${options.maxMemories}`,
      );
    }
    if (
      !Number.isSafeInteger(options.maxTotalBytes)
      || options.maxTotalBytes <= 0
    ) {
      throw new Error(
        `invalid process memory admission byte budget: ${options.maxTotalBytes}`,
      );
    }
    this.retirementAdmissionMemoryThreshold =
      options.retirementAdmissionMemoryThreshold
      ?? RETIREMENT_ADMISSION_MEMORY_THRESHOLD;
    this.retirementAdmissionByteThreshold =
      options.retirementAdmissionByteThreshold
      ?? Math.min(
        options.maxTotalBytes,
        DEFAULT_RETIREMENT_ADMISSION_BYTE_THRESHOLD_CAP,
      );
    this.retirementBackpressureMs = options.retirementBackpressureMs ?? 50;
    this.forkCopy = options.forkCopy ?? DEFAULT_FORK_ADDRESS_SPACE_COPY;
    if (this.forkCopy !== "sparse" && this.forkCopy !== "dense") {
      throw new Error(
        `invalid fork address-space copy mode: ${String(options.forkCopy)}`,
      );
    }
    this.maxRetirementTelemetryRecords =
      options.maxRetirementTelemetryRecords ?? 256;
    if (
      !Number.isSafeInteger(this.retirementAdmissionMemoryThreshold)
      || this.retirementAdmissionMemoryThreshold <= 0
    ) {
      throw new Error(
        "invalid process memory retirement count admission threshold: " +
        this.retirementAdmissionMemoryThreshold,
      );
    }
    if (
      !Number.isSafeInteger(this.retirementAdmissionByteThreshold)
      || this.retirementAdmissionByteThreshold <= 0
    ) {
      throw new Error(
        "invalid process memory retirement byte admission threshold: " +
        this.retirementAdmissionByteThreshold,
      );
    }
    if (
      !Number.isSafeInteger(this.retirementBackpressureMs)
      || this.retirementBackpressureMs < 0
    ) {
      throw new Error(
        `invalid process memory retirement backpressure interval: ${this.retirementBackpressureMs}`,
      );
    }
    if (
      !Number.isSafeInteger(this.maxRetirementTelemetryRecords)
      || this.maxRetirementTelemetryRecords < 0
    ) {
      throw new Error(
        `invalid process memory retirement telemetry bound: ${this.maxRetirementTelemetryRecords}`,
      );
    }
    this.retirementRegistry = typeof FinalizationRegistry === "function"
      ? new FinalizationRegistry<{
          allocationId: number;
          targetId: number;
        }>((target) => {
          const record = this.records.get(target.allocationId);
          if (!record?.pendingTargets.delete(target.targetId)) return;
          this.finishRetirementIfCollected(record);
        })
      : undefined;
  }

  acquire(request: ProcessMemoryAllocationRequest): ProcessMemoryLease {
    if (this.options.createMemoryAsync) {
      throw new Error("This host requires asynchronous process memory allocation");
    }
    return this.acquireInternal(request);
  }

  get hasAsyncMemoryFactory(): boolean {
    return this.options.createMemoryAsync !== undefined;
  }

  /**
   * Capture a committed fork before the first yield. Both the temporary
   * snapshot and the child's fresh address space pass admission together.
   * A sibling exec can retire the parent while construction is pending;
   * it cannot change the bytes this child inherits.
   */
  /**
   * Copy a fork parent's address space into a buffer or Memory this
   * allocator has just created, using the configured `forkCopy` mode.
   */
  copyForkAddressSpace(
    destination: ArrayBufferLike,
    source: ArrayBufferLike,
  ): void {
    copyProcessAddressSpace(this.forkCopy, destination, source);
  }

  acquireForkClone(
    parentMemory: WebAssembly.Memory,
    ptrWidth: 4 | 8,
    maximumPages: number,
  ): Promise<ProcessMemoryLease> {
    if (!this.options.createMemoryAsync) {
      return Promise.resolve(acquireForkMemoryClone(
        this, parentMemory, ptrWidth, maximumPages,
      ));
    }
    const source = parentMemory.buffer;
    return this.acquireAsynchronously({
      ptrWidth,
      initialPages: source.byteLength / WASM_PAGE_SIZE,
      maximumPages,
    }, source);
  }

  /**
   * Allocate fresh process memory, waiting through the retirement gate and
   * retrying engine refusals as `admitWhenAvailable` does.
   *
   * Healthy sequential churn should not surface the internal retirement
   * throttle as a guest errno. The bounded timeout preserves EAGAIN as a
   * truthful fallback if admission cannot recover.
   */
  acquireWhenAvailable(
    request: ProcessMemoryAllocationRequest,
    timeoutMs = Math.max(250, this.retirementBackpressureMs * 4),
  ): Promise<ProcessMemoryLease> {
    this.validateRequest(request);
    // The first attempt admits before this returns, so a concurrent
    // creator already sees its charge.
    return this.retryAdmission(
      request.initialPages * WASM_PAGE_SIZE,
      () => this.options.createMemoryAsync
        ? this.acquireAsynchronously(request)
        : this.acquire(request),
      timeoutMs,
      false,
    );
  }

  async waitForRetirementBacklogCapacity(
    requestedBytes: number,
    timeoutMs = Math.max(250, this.retirementBackpressureMs * 4),
  ): Promise<void> {
    if (!Number.isSafeInteger(requestedBytes) || requestedBytes <= 0) {
      throw new Error(
        `invalid process memory retirement admission size: ${requestedBytes}`,
      );
    }
    if (!Number.isSafeInteger(timeoutMs) || timeoutMs < 0) {
      throw new Error(
        `invalid process memory retirement admission timeout: ${timeoutMs}`,
      );
    }
    if (!this.retirementBacklogSaturated()) return;

    let wake!: () => void;
    const awakened = new Promise<void>((resolve) => {
      wake = resolve;
      this.retirementBacklogWaiters.add(resolve);
    });
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      await Promise.race([
        awakened,
        new Promise<void>((resolve) => {
          timer = setTimeout(resolve, timeoutMs);
        }),
      ]);
    } finally {
      this.retirementBacklogWaiters.delete(wake);
      if (timer !== undefined) clearTimeout(timer);
    }
    if (this.retirementBacklogSaturated()) {
      throw this.createRetirementBacklogError(requestedBytes);
    }
  }

  /**
   * Run `admit` once the retirement backlog has room, and again whenever
   * the backlog refuses it, until the same deadline exec waits for.
   *
   * WHY: fork admits and copies its clone in one synchronous step, so it
   * waits for room first. One wait is not enough: every waiter wakes when
   * a slot frees, and another exit can fill that slot before the fork runs,
   * so its admission throws and a build's shell reports "Cannot fork".
   * `admit` runs with no yield after each wait, and runs whole again on a
   * retry, so a fork re-checks its parent generation each time.
   *
   * When the engine refuses to construct the memory, `admit` runs again
   * after the next observed collection or 50 ms, for up to 5 s, as long as
   * retired memories still await collection. If none do, the live memories
   * alone reach the engine's limit and the refusal is ENOMEM at once. If some
   * still do at the deadline, the failure is EAGAIN.
   */
  admitWhenAvailable<T>(
    requestedBytes: number,
    admit: () => T | Promise<T>,
    timeoutMs = Math.max(250, this.retirementBackpressureMs * 4),
  ): Promise<T> {
    return this.retryAdmission(requestedBytes, admit, timeoutMs, true);
  }

  private async retryAdmission<T>(
    requestedBytes: number,
    admit: () => T | Promise<T>,
    timeoutMs: number,
    waitFirst: boolean,
  ): Promise<T> {
    const start = Date.now();
    let gateDeadline = start + timeoutMs;
    const refusalDeadline = start + ENGINE_REFUSAL_RETRY_DEADLINE_MS;
    for (let attempt = 0; ; attempt += 1) {
      if (waitFirst || attempt > 0) {
        await this.waitForRetirementBacklogCapacity(
          requestedBytes,
          Math.max(0, gateDeadline - Date.now()),
        );
      }
      try {
        return await admit();
      } catch (error) {
        if (error instanceof ProcessMemoryRetirementBacklogError) {
          if (Date.now() >= gateDeadline) throw error;
          continue;
        }
        if (!(error instanceof ProcessMemoryEngineRefusalError)) throw error;
        await this.waitAfterEngineRefusal(error, refusalDeadline);
        // Time spent waiting for collection is not time the gate refused.
        gateDeadline = Math.max(gateDeadline, Date.now() + timeoutMs);
      }
    }
  }

  /**
   * Wait for a refused construction to be worth retrying, or throw the
   * errno that describes why it is not.
   */
  private async waitAfterEngineRefusal(
    refusal: ProcessMemoryEngineRefusalError,
    deadline: number,
  ): Promise<void> {
    const uncollected = this.uncollectedRetirements();
    if (uncollected.memories === 0) throw refusal;
    const remainingMs = deadline - Date.now();
    if (remainingMs <= 0) {
      throw new ProcessMemoryRetirementBacklogError(
        "Engine refused process memory while retired memories await collection",
        refusal.requestedBytes,
        uncollected.memories,
        uncollected.bytes,
        this.retirementAdmissionMemoryThreshold,
        this.retirementAdmissionByteThreshold,
        { cause: refusal },
      );
    }
    let wake!: () => void;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      await new Promise<void>((resolve) => {
        wake = resolve;
        this.collectionWaiters.add(resolve);
        timer = setTimeout(
          resolve,
          Math.min(ENGINE_REFUSAL_RETRY_INTERVAL_MS, remainingMs),
        );
      });
    } finally {
      this.collectionWaiters.delete(wake);
      if (timer !== undefined) clearTimeout(timer);
    }
  }

  /**
   * Retired memories not yet reported collected. Records evicted from the
   * bounded telemetry ledger are older than any kept, so they are left out.
   */
  private uncollectedRetirements(): { memories: number; bytes: number } {
    let memories = 0;
    let bytes = 0;
    for (const record of this.records.values()) {
      if (record.state !== "retiring" || record.finalizationObserved) continue;
      memories += 1;
      bytes = this.safeAdd(bytes, record.accountedBytes);
    }
    return { memories, bytes };
  }

  private admitAllocation(
    request: ProcessMemoryAllocationRequest,
    snapshotBytes = 0,
  ): number {
    this.validateRequest(request);
    this.refreshOwnedBytes();
    const requestedBytes = this.safeAdd(
      request.initialPages * WASM_PAGE_SIZE, snapshotBytes,
    );
    if (requestedBytes > this.options.maxTotalBytes) {
      throw new ProcessMemoryCapacityError(
        `Process memory request exceeds admission budget ${this.options.maxTotalBytes}`,
        requestedBytes, this.liveBytes, this.options.maxTotalBytes,
      );
    }
    this.requireAllocationCapacity(requestedBytes);
    return requestedBytes;
  }

  private acquireInternal(
    request: ProcessMemoryAllocationRequest,
  ): ProcessMemoryLease {
    this.admitAllocation(request);
    return this.registerFreshMemory(request, this.createMemory(request), "allocator");
  }

  private acquireAsynchronously(
    request: ProcessMemoryAllocationRequest,
    source?: ArrayBufferLike,
  ): Promise<ProcessMemoryLease> {
    // Copy the descriptor too: callers cannot alter an admitted request
    // while another worker is constructing its memory.
    const admitted = { ...request };
    const reservedBytes = this.admitAllocation(admitted, source?.byteLength);
    this.pendingAllocations += 1;
    this.pendingAllocationBytes = this.safeAdd(
      this.pendingAllocationBytes, reservedBytes,
    );
    let snapshot: ArrayBuffer | undefined;
    try {
      if (source !== undefined) {
        snapshot = new ArrayBuffer(source.byteLength);
        this.copyForkAddressSpace(snapshot, source);
      }
    } catch (error) {
      this.releaseAllocationReservation(reservedBytes);
      throw error;
    }
    return this.finishAsyncAllocation(admitted, reservedBytes, snapshot);
  }

  private async finishAsyncAllocation(
    request: ProcessMemoryAllocationRequest,
    reservedBytes: number,
    snapshot?: ArrayBuffer,
  ): Promise<ProcessMemoryLease> {
    try {
      let memory: WebAssembly.Memory;
      try {
        memory = await this.options.createMemoryAsync!(request);
      } catch (error) {
        this.rethrowNativeConstructionFailure(error, reservedBytes);
      }
      const buffer = memory.buffer as ArrayBufferLike;
      if (!(memory instanceof WebAssembly.Memory)
        || !(buffer instanceof SharedArrayBuffer)
        || buffer.byteLength !== request.initialPages * WASM_PAGE_SIZE
        || this.allocatedMemories.has(memory)) {
        throw new Error("Host did not construct the requested fresh process memory");
      }
      // Guests can grow their own memories during the await. Recheck the
      // sampled budget before exposing this new address space to the kernel.
      this.refreshOwnedBytes();
      if (this.liveBytes + this.pendingAllocationBytes > this.options.maxTotalBytes) {
        throw new ProcessMemoryCapacityError(
          "Process memory grew beyond the pending allocation budget",
          reservedBytes, this.liveBytes, this.options.maxTotalBytes,
        );
      }
      const lease = this.registerFreshMemory(request, memory, "callback");
      try {
        if (snapshot !== undefined) {
          this.copyForkAddressSpace(memory.buffer, snapshot);
        }
        return lease;
      } catch (error) {
        lease.release();
        throw error;
      }
    } finally {
      this.releaseAllocationReservation(reservedBytes);
    }
  }

  private releaseAllocationReservation(bytes: number): void {
    this.pendingAllocations -= 1;
    this.pendingAllocationBytes -= bytes;
  }

  private registerFreshMemory(
    request: ProcessMemoryAllocationRequest,
    memory: WebAssembly.Memory,
    creator: "allocator" | "callback",
  ): ProcessMemoryLease {
    this.allocatedMemories.add(memory);
    const record: ProcessMemoryRecord = {
      allocationId: this.nextAllocationId++,
      // Callback-created Memory may already have escaped in its creator.
      // Even the current browser factory stays unknown until a source-bound
      // construction receipt is part of its allocator contract.
      executionOwner: createExecutionOwner(creator === "callback"),
      memory,
      ptrWidth: request.ptrWidth,
      maximumPages: request.maximumPages,
      accountedBytes: memory.buffer.byteLength,
      state: "leased",
      activeAliases: 1,
      forcedTerminationObserved: false,
      retirementBackpressureActive: false,
      finalizationObserved: false,
      telemetryQueued: false,
      pendingTargets: new Map(),
    };
    this.records.set(record.allocationId, record);
    this.recordsByMemory.set(memory, record);
    this.liveMemories += 1;
    this.liveBytes = this.safeAdd(this.liveBytes, record.accountedBytes);
    this.observeTargetRecord(record, memory);
    this.observeTargetRecord(record, memory.buffer);
    return this.createLease(record);
  }

  private createLease(record: ProcessMemoryRecord): ProcessMemoryLease {
    const memory = record.memory;
    if (!memory || record.state !== "leased") {
      throw new Error("Cannot create a lease for retired process memory");
    }
    return new OwnedProcessMemoryLease(
      memory,
      record.ptrWidth,
      record.maximumPages,
      record.executionOwner,
      () => this.retainRecord(record),
      (retirementMode) => this.releaseRecord(record, retirementMode),
    );
  }

  private retainRecord(record: ProcessMemoryRecord): ProcessMemoryLease {
    if (
      this.records.get(record.allocationId) !== record
      || record.state !== "leased"
      || !record.memory
      || record.activeAliases <= 0
    ) {
      throw new Error("Process memory record is not an active lease");
    }
    if (record.forcedTerminationObserved) {
      throw new Error("Cannot retain process memory after forced termination");
    }
    if (record.activeAliases === Number.MAX_SAFE_INTEGER) {
      throw new Error("Process memory alias count exceeds JavaScript precision");
    }
    record.activeAliases += 1;
    advanceExecutionAdmission(record.executionOwner);
    return this.createLease(record);
  }

  /**
   * Record a persistent wrapper or buffer generation that can keep one process
   * address space reachable from the kernel Worker realm.
   */
  observeTarget(memory: WebAssembly.Memory, target: object): void {
    const record = this.recordsByMemory.get(memory);
    if (!record || record.state !== "leased") {
      throw new Error("Cannot observe a target for unknown process memory");
    }
    this.observeTargetRecord(record, target);
  }

  clear(): void {
    if (this.pendingAllocations !== 0) {
      throw new Error("Cannot clear process memory allocator with pending allocations");
    }
    for (const record of this.records.values()) {
      if (record.state === "leased") {
        throw new Error(
          "Cannot clear process memory allocator with leased memory",
        );
      }
      if (record.retirementBackpressureTimer !== undefined) {
        clearTimeout(record.retirementBackpressureTimer);
      }
      for (const token of record.pendingTargets.values()) {
        this.retirementRegistry?.unregister(token);
      }
    }
    this.records.clear();
    this.retirementTelemetryOrder.length = 0;
    this.liveMemories = 0;
    this.liveBytes = 0;
    this.retirementBacklogMemories = 0;
    this.retirementBacklogBytes = 0;
    this.retirementTelemetryRecords = 0;
    this.notifyRetirementBacklogWaiters();
    this.notifyCollectionWaiters();
  }

  getRetirementStats(): ProcessMemoryRetirementStats {
    let pendingRetirements = 0;
    let pendingRetiredBytes = 0;
    let liveAliases = 0;
    for (const record of this.records.values()) {
      if (record.state === "leased") {
        liveAliases = this.safeAdd(liveAliases, record.activeAliases);
      } else {
        pendingRetirements += 1;
        pendingRetiredBytes = this.safeAdd(
          pendingRetiredBytes,
          record.accountedBytes,
        );
      }
    }
    return {
      observedRetirements: this.observedRetirements,
      observedFinalizations: this.observedFinalizations,
      liveMemories: this.liveMemories,
      liveAliases,
      liveBytes: this.liveBytes,
      pendingRetirements,
      pendingRetiredBytes,
      retirementBacklogMemories: this.retirementBacklogMemories,
      retirementBacklogBytes: this.retirementBacklogBytes,
      chargedMemories:
        this.liveMemories + this.pendingAllocations + this.retirementBacklogMemories,
      chargedBytes: this.safeAdd(
        this.safeAdd(this.liveBytes, this.pendingAllocationBytes),
        this.retirementBacklogBytes,
      ),
    };
  }

  private releaseRecord(
    record: ProcessMemoryRecord,
    retirementMode: "quiescent" | "forced",
  ): void {
    if (
      this.records.get(record.allocationId) !== record
      || record.state !== "leased"
      || record.activeAliases <= 0
    ) {
      throw new Error("Process memory record is not an active lease");
    }

    if (retirementMode === "forced") {
      record.forcedTerminationObserved = true;
      record.executionOwner.forced = true;
      record.executionOwner.unknown = true;
    }
    advanceExecutionAdmission(record.executionOwner);
    if (record.activeAliases > 1) {
      record.activeAliases -= 1;
      return;
    }

    const memory = record.memory;
    if (!memory) {
      throw new Error("Process memory record lost its active Memory");
    }
    this.observeTargetRecord(record, memory.buffer);
    const actualBytes = memory.buffer.byteLength;
    if (actualBytes < record.accountedBytes) {
      throw new Error("WebAssembly.Memory unexpectedly shrank");
    }
    this.liveBytes = this.safeAdd(
      this.liveBytes,
      actualBytes - record.accountedBytes,
    );
    // Publish the final token consumption only after every fallible backing
    // check. If an integrity check throws, the caller still owns a retryable
    // lease rather than leaving a leased record with zero aliases.
    record.activeAliases = 0;
    record.accountedBytes = actualBytes;
    this.liveBytes = Math.max(0, this.liveBytes - actualBytes);
    this.liveMemories = Math.max(0, this.liveMemories - 1);
    this.recordsByMemory.delete(memory);
    record.state = "retiring";
    record.executionOwner.retired = true;
    record.retirementMode = record.forcedTerminationObserved
      ? "forced"
      : "quiescent";
    record.retirementBackpressureActive = true;
    record.memory = undefined;
    this.retirementBacklogMemories += 1;
    this.retirementBacklogBytes = this.safeAdd(
      this.retirementBacklogBytes,
      actualBytes,
    );
    this.observedRetirements += 1;
    const notice: ProcessMemoryRetirementNotice = Object.freeze({
      retirementId: record.allocationId,
      retirementMode: record.retirementMode,
      ptrWidth: record.ptrWidth,
      maximumPages: record.maximumPages,
      byteLength: record.accountedBytes,
      trackedTargets: record.pendingTargets.size,
    });
    // WHY: fork/exec churn can create memories faster than the engine
    // collects retired ones, and no API frees one sooner. Counting each
    // retirement for a fixed window paces turnover; see
    // RETIREMENT_ADMISSION_MEMORY_THRESHOLD. A timer, not finalization, ends
    // the window, so late or absent FinalizationRegistry callbacks never
    // block admission for good.
    const allocationId = record.allocationId;
    record.retirementBackpressureTimer = setTimeout(() => {
      this.releaseRetirementBackpressure(allocationId);
    }, this.retirementBackpressureMs);
    const hook = this.options.retirementPressureHook;
    if (hook) {
      setTimeout(() => {
        try {
          hook(notice);
        } catch {
          // Collection pressure is diagnostic/backstop only. A broken hook
          // must not change ownership or capacity state.
        }
      }, 0);
    }
    this.finishRetirementIfCollected(record);
  }

  private requireAllocationCapacity(
    requestedBytes: number,
  ): void {
    if (this.retirementBacklogSaturated()) {
      throw this.createRetirementBacklogError(requestedBytes);
    }
    if (this.liveMemories + this.pendingAllocations >= this.options.maxMemories) {
      throw new ProcessMemoryCapacityError(
        `Live process memory object budget ${this.options.maxMemories} is exhausted`,
        requestedBytes,
        this.liveBytes,
        this.options.maxTotalBytes,
      );
    }
    if (this.liveBytes + this.pendingAllocationBytes + requestedBytes > this.options.maxTotalBytes) {
      throw new ProcessMemoryCapacityError(
        `Live process memory admission budget ${this.options.maxTotalBytes} is exhausted`,
        requestedBytes,
        this.liveBytes,
        this.options.maxTotalBytes,
      );
    }
  }

  private retirementBacklogSaturated(): boolean {
    return (
      this.retirementBacklogMemories >=
        this.retirementAdmissionMemoryThreshold
      || this.retirementBacklogBytes >=
        this.retirementAdmissionByteThreshold
    );
  }

  private createRetirementBacklogError(
    requestedBytes: number,
  ): ProcessMemoryRetirementBacklogError {
    return new ProcessMemoryRetirementBacklogError(
      "Process memory retirement backlog is temporarily saturated",
      requestedBytes,
      this.retirementBacklogMemories,
      this.retirementBacklogBytes,
      this.retirementAdmissionMemoryThreshold,
      this.retirementAdmissionByteThreshold,
    );
  }

  private validateRequest(request: ProcessMemoryAllocationRequest): void {
    if (request.ptrWidth !== 4 && request.ptrWidth !== 8) {
      throw new Error(`invalid process pointer width: ${request.ptrWidth}`);
    }
    if (
      !Number.isSafeInteger(request.initialPages)
      || request.initialPages <= 0
      || !Number.isSafeInteger(request.maximumPages)
      || request.maximumPages < request.initialPages
    ) {
      throw new Error(
        `invalid process memory pages: ${request.initialPages}/${request.maximumPages}`,
      );
    }
    const requestedBytes = request.initialPages * WASM_PAGE_SIZE;
    const maximumBytes = request.maximumPages * WASM_PAGE_SIZE;
    if (
      !Number.isSafeInteger(requestedBytes)
      || !Number.isSafeInteger(maximumBytes)
    ) {
      throw new Error(`process memory byte length is not a safe integer`);
    }
  }

  private createMemory(
    request: ProcessMemoryAllocationRequest,
  ): WebAssembly.Memory {
    try {
      const memory = request.ptrWidth === 8
        ? new WebAssembly.Memory({
            initial: BigInt(request.initialPages),
            maximum: BigInt(request.maximumPages),
            shared: true,
            address: "i64",
          } as unknown as WebAssembly.MemoryDescriptor)
        : new WebAssembly.Memory({
            initial: request.initialPages,
            maximum: request.maximumPages,
            shared: true,
          });
      recordComparisonMemoryShape(memory, request.ptrWidth, true, request.maximumPages);
      return memory;
    } catch (error) {
      this.rethrowNativeConstructionFailure(error, request.initialPages * WASM_PAGE_SIZE);
    }
  }

  private rethrowNativeConstructionFailure(error: unknown, requestedBytes: number): never {
    if (isEngineMemoryRefusal(error)) {
      throw new ProcessMemoryEngineRefusalError(
        `Native process memory construction failed: ${
          error instanceof Error ? error.message : String(error)
        }`,
        requestedBytes,
        this.liveBytes,
        this.options.maxTotalBytes,
        { cause: error },
      );
    }
    throw error;
  }

  private refreshOwnedBytes(): void {
    let liveBytes = 0;
    let liveMemories = 0;
    for (const record of this.records.values()) {
      if (record.state !== "leased") continue;
      const memory = record.memory;
      if (!memory) {
        throw new Error("Live process memory record lost its Memory");
      }
      this.observeTargetRecord(record, memory.buffer);
      const actualBytes = memory.buffer.byteLength;
      if (actualBytes < record.accountedBytes) {
        throw new Error("WebAssembly.Memory unexpectedly shrank");
      }
      record.accountedBytes = actualBytes;
      liveMemories += 1;
      liveBytes = this.safeAdd(liveBytes, actualBytes);
    }
    this.liveMemories = liveMemories;
    this.liveBytes = liveBytes;
  }

  private observeTargetRecord(
    record: ProcessMemoryRecord,
    target: object,
  ): void {
    if (!this.retirementRegistry) return;
    const observed = this.observedTargets.get(target);
    if (observed) {
      if (observed.allocationId === record.allocationId) return;
      // WHY: one wrapper can retain only the backing it was created from.
      // Silently treating it as evidence for two generations would make the
      // second retirement look collectible when the registry only tracks the
      // first registration.
      throw new Error(
        "Process memory observation target belongs to another allocation",
      );
    }
    const targetId = this.nextTargetId++;
    const unregisterToken = {};
    this.observedTargets.set(target, {
      allocationId: record.allocationId,
      targetId,
    });
    record.pendingTargets.set(targetId, unregisterToken);
    this.retirementRegistry.register(
      target,
      { allocationId: record.allocationId, targetId },
      unregisterToken,
    );
  }

  private finishRetirementIfCollected(record: ProcessMemoryRecord): void {
    if (
      !this.retirementRegistry
      || record.state !== "retiring"
      || record.finalizationObserved
      || record.pendingTargets.size !== 0
    ) {
      return;
    }
    record.finalizationObserved = true;
    this.observedFinalizations += 1;
    this.notifyCollectionWaiters();
    if (!record.retirementBackpressureActive) {
      this.removeRetirementRecord(record);
    }
  }

  private releaseRetirementBackpressure(allocationId: number): void {
    const record = this.records.get(allocationId);
    if (
      !record
      || record.state !== "retiring"
      || !record.retirementBackpressureActive
    ) {
      return;
    }
    record.retirementBackpressureTimer = undefined;
    record.retirementBackpressureActive = false;
    this.retirementBacklogMemories = Math.max(
      0,
      this.retirementBacklogMemories - 1,
    );
    this.retirementBacklogBytes = Math.max(
      0,
      this.retirementBacklogBytes - record.accountedBytes,
    );
    if (!this.retirementBacklogSaturated()) {
      this.notifyRetirementBacklogWaiters();
    }
    if (!this.retirementRegistry || record.finalizationObserved) {
      this.removeRetirementRecord(record);
      return;
    }
    record.telemetryQueued = true;
    this.retirementTelemetryRecords += 1;
    this.retirementTelemetryOrder.push(record.allocationId);
    this.trimRetirementTelemetry();
  }

  private trimRetirementTelemetry(): void {
    while (
      this.retirementTelemetryRecords >
      this.maxRetirementTelemetryRecords
    ) {
      const allocationId = this.retirementTelemetryOrder.shift();
      if (allocationId === undefined) return;
      const record = this.records.get(allocationId);
      if (!record?.telemetryQueued) continue;
      this.removeRetirementRecord(record);
    }
  }

  private removeRetirementRecord(record: ProcessMemoryRecord): void {
    if (
      record.state !== "retiring"
      || record.retirementBackpressureActive
      || !this.records.delete(record.allocationId)
    ) {
      return;
    }
    if (record.telemetryQueued) {
      record.telemetryQueued = false;
      this.retirementTelemetryRecords = Math.max(
        0,
        this.retirementTelemetryRecords - 1,
      );
    }
    for (const token of record.pendingTargets.values()) {
      this.retirementRegistry?.unregister(token);
    }
    record.pendingTargets.clear();
  }

  private notifyRetirementBacklogWaiters(): void {
    for (const wake of this.retirementBacklogWaiters) wake();
    this.retirementBacklogWaiters.clear();
  }

  private notifyCollectionWaiters(): void {
    for (const wake of this.collectionWaiters) wake();
    this.collectionWaiters.clear();
  }

  private safeAdd(left: number, right: number): number {
    const result = left + right;
    return Number.isSafeInteger(result) ? result : Number.MAX_SAFE_INTEGER;
  }
}

/**
 * Acquire and synchronously populate the exact address-space generation for a
 * committed fork.
 *
 * WHY: host fork launch later awaits module compilation and Worker teardown.
 * A sibling exec may retire the parent's lease during either await. Copying
 * into this independently owned fresh lease before the first yield prevents
 * that race from changing the child's fork snapshot.
 */
export function acquireForkMemoryClone(
  allocator: ProcessMemoryAllocator,
  parentMemory: WebAssembly.Memory,
  ptrWidth: 4 | 8,
  maximumPages: number,
): ProcessMemoryLease {
  const parentBytes = parentMemory.buffer.byteLength;
  if (parentBytes % WASM_PAGE_SIZE !== 0) {
    throw new Error(`fork parent memory is not page-aligned: ${parentBytes}`);
  }
  // WHY: this synchronous admission check is part of the fork snapshot
  // transaction. It cannot await, because another parent thread could mutate
  // Memory during a yield, but it must reject saturated retired-memory debt
  // before constructing and copying another complete address space.
  const lease = allocator.acquire({
    ptrWidth,
    initialPages: parentBytes / WASM_PAGE_SIZE,
    maximumPages,
  });
  try {
    allocator.copyForkAddressSpace(lease.memory.buffer, parentMemory.buffer);
    return lease;
  } catch (error) {
    // This clone has not been registered or exposed to a Worker, so it can be
    // safely retired immediately.
    lease.release();
    throw error;
  }
}

const PROCESS_MEMORY_DENSE_COPY_CHUNK_BYTES = 64 * 1024 * 1024;

/**
 * Copy equal-length process address spaces with the given fork copy mode.
 *
 * WHY: the destination must be a buffer or Memory created for this copy,
 * so it is still all zero. Every caller passes one today. The `"sparse"`
 * mode depends on that: it leaves a destination page untouched where the
 * source page is zero. Any future reuse or pooling of process memory must
 * zero the destination first or use `"dense"`. Otherwise a fork child would
 * keep the previous owner's bytes wherever its parent's page is zero.
 */
export function copyProcessAddressSpace(
  mode: ForkAddressSpaceCopy,
  destination: ArrayBufferLike,
  source: ArrayBufferLike,
): void {
  if (mode === "dense") {
    copyArrayBufferInChunks(destination, source);
  } else {
    copyIntoZeroedArrayBuffer(destination, source);
  }
}

/**
 * Copy equal-length process address spaces without relying on one potentially
 * multi-gigabyte TypedArray view. Writes every byte.
 */
export function copyArrayBufferInChunks(
  destination: ArrayBufferLike,
  source: ArrayBufferLike,
  chunkBytes = PROCESS_MEMORY_DENSE_COPY_CHUNK_BYTES,
): void {
  if (destination.byteLength !== source.byteLength) {
    throw new Error(
      `process memory copy length mismatch: ${source.byteLength}/${destination.byteLength}`,
    );
  }
  if (!Number.isSafeInteger(chunkBytes) || chunkBytes <= 0) {
    throw new Error(`invalid process memory copy chunk length: ${chunkBytes}`);
  }
  for (let offset = 0; offset < source.byteLength; offset += chunkBytes) {
    const length = Math.min(chunkBytes, source.byteLength - offset);
    new Uint8Array(destination, offset, length).set(
      new Uint8Array(source, offset, length),
    );
  }
}

/**
 * Copy equal-length process address spaces into a destination that is still
 * all zero, one Wasm page at a time.
 *
 * WHY: every caller copies into a buffer or Memory it has just created, so the
 * destination is all zero. Skipping all-zero source chunks leaves those
 * destination pages untouched, so the host never commits them. A forked PHP
 * address space is often more than half zero pages. The views cover at most
 * one dense copy chunk, never a multi-gigabyte address space.
 */
export function copyIntoZeroedArrayBuffer(
  destination: ArrayBufferLike,
  source: ArrayBufferLike,
  chunkBytes = WASM_PAGE_SIZE,
): void {
  if (destination.byteLength !== source.byteLength) {
    throw new Error(
      `process memory copy length mismatch: ${source.byteLength}/${destination.byteLength}`,
    );
  }
  if (!Number.isSafeInteger(chunkBytes) || chunkBytes <= 0 || chunkBytes % 4 !== 0) {
    throw new Error(`invalid process memory copy chunk length: ${chunkBytes}`);
  }
  // A window holds whole chunks, so no chunk is split between two views.
  const windowBytes = Math.max(
    chunkBytes,
    PROCESS_MEMORY_DENSE_COPY_CHUNK_BYTES
      - PROCESS_MEMORY_DENSE_COPY_CHUNK_BYTES % chunkBytes,
  );
  for (let start = 0; start < source.byteLength; start += windowBytes) {
    const end = Math.min(start + windowBytes, source.byteLength);
    const words = new Int32Array(source, start, (end - start) >> 2);
    for (let offset = start; offset < end; offset += chunkBytes) {
      const length = Math.min(chunkBytes, end - offset);
      const firstWord = (offset - start) >> 2;
      if (
        wordsAreZero(words, firstWord, firstWord + (length >> 2))
        && ((length & 3) === 0
          || new Uint8Array(source, offset + length - (length & 3), length & 3)
            .every((byte) => byte === 0))
      ) continue;
      new Uint8Array(destination, offset, length).set(
        new Uint8Array(source, offset, length),
      );
    }
  }
}

/**
 * Whether `words[from]` up to `words[to]` are all zero.
 *
 * WHY eight words at a time: most of a small process's address space is
 * zero, so a fork spends its copy reading zeros, not copying. A shell forks
 * with 17 of 161 pages in use, and testing one word at a time took 1.0 to
 * 2.4 ms of each fork, by engine. This loop takes 0.3 to 0.8 ms. Wider
 * elements are not faster: BigInt64Array is several times slower in
 * Chromium and WebKit.
 */
function wordsAreZero(words: Int32Array, from: number, to: number): boolean {
  let index = from;
  for (const last = to - 7; index < last; index += 8) {
    if ((words[index] | words[index + 1] | words[index + 2] | words[index + 3]
      | words[index + 4] | words[index + 5] | words[index + 6] | words[index + 7]) !== 0) {
      return false;
    }
  }
  for (; index < to; index++) if (words[index] !== 0) return false;
  return true;
}

export function growMemoryToCover(
  memory: WebAssembly.Memory,
  endOffset: number,
  ptrWidth: 4 | 8 = 4,
): void {
  const grow = (delta: number): number =>
    Number(memory.grow((ptrWidth === 8 ? BigInt(delta) : delta) as number));
  const requiredPages = Math.ceil(endOffset / WASM_PAGE_SIZE);
  let currentPages = Math.ceil(memory.buffer.byteLength / WASM_PAGE_SIZE);
  while (currentPages < requiredPages) {
    try {
      grow(requiredPages - currentPages);
      return;
    } catch (error) {
      // Another thread of the process can grow the memory after its size was
      // read here, with memory.grow. The delta then reaches past the maximum
      // although the range fits, so take the size again. Growing by zero
      // pages returns the live size; an unchanged one is a real failure.
      const livePages = grow(0);
      if (livePages <= currentPages) throw error;
      currentPages = livePages;
    }
  }
}
