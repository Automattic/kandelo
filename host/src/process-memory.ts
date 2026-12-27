import { keepReachable } from "./keep-reachable";
import { recordComparisonMemoryShape } from "./process-snapshot-comparator";
import { WASM_PAGE_SIZE } from "./constants";
import {
  PROCESS_MEMORY_FORK_SAVE_BUFFER_SIZE,
  PROCESS_MEMORY_FORK_SAVE_CONTROL_PREFIX_SIZE,
} from "./generated/abi";

export const FORK_SAVE_BUFFER_SIZE = PROCESS_MEMORY_FORK_SAVE_BUFFER_SIZE;
export const FORK_SAVE_CONTROL_PREFIX_SIZE = PROCESS_MEMORY_FORK_SAVE_CONTROL_PREFIX_SIZE;

/** Where everything is in the image of a memory-group process, as the kernel
 * tells it. Of an ordinary one a host sees only its `ProcessLayout`. */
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

/**
 * Whether a `WebAssembly.Memory` constructor failure is the engine refusing
 * to reserve memory. JavaScriptCore and V8 throw `RangeError`;
 * SpiderMonkey throws the string "out of memory" at its buffer limit.
 */
export function isEngineMemoryRefusal(error: unknown): boolean {
  return error instanceof RangeError
    || (error !== null && typeof error !== "object" && typeof error !== "function");
}

export function newProcessMemory(request: ProcessMemoryAllocationRequest): WebAssembly.Memory {
  const memory = constructProcessMemory(request);
  recordComparisonMemoryShape(memory, request.ptrWidth, true, request.maximumPages);
  return memory;
}

/** Self-contained: its source also runs in a Worker made only for this. */
export function constructProcessMemory(request: ProcessMemoryAllocationRequest): WebAssembly.Memory {
  return new WebAssembly.Memory(request.ptrWidth === 8
    ? {
        initial: BigInt(request.initialPages),
        maximum: BigInt(request.maximumPages),
        shared: true,
        address: "i64",
      } as unknown as WebAssembly.MemoryDescriptor
    : {
        initial: request.initialPages,
        maximum: request.maximumPages,
        shared: true,
      });
}

/**
 * How much ended processes' memory builds up before a host that can run its
 * collector does. A collection takes about 9 ms in the kernel worker of a
 * full machine, so this is 1-2% of the time of a build that starts Ruby or a
 * compiler for each step.
 * Evidence: docs/measurements/2026-12-25-process-memory-collection.md.
 */
export const COLLECTION_RETIRED_BYTES = 256 * 1024 * 1024;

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
 *
 * The buffer is the same size whatever a process used, so on V8 about 16
 * ended processes stay resident: gigabytes when each used 200 MiB. A host
 * that can run its collector passes `collect`, which runs each time
 * `COLLECTION_RETIRED_BYTES` have been retired.
 */
export function createProcessMemoryRetirementPressureHook(
  pressureBytes = 4 * 1024 * 1024,
  collect?: () => void,
): (endedBytes: number) => void {
  if (!Number.isSafeInteger(pressureBytes) || pressureBytes < 0) {
    throw new Error(
      `invalid process memory retirement pressure: ${pressureBytes}`,
    );
  }
  let pending = false;
  let retiredBytes = 0;
  return (endedBytes) => {
    if (pressureBytes === 0) return;
    retiredBytes += endedBytes;
    if (pending) return;
    pending = true;
    setTimeout(() => {
      // WHY: a bounded ordinary allocation makes native-memory churn visible
      // to current engines. It is only a reclamation nudge; ownership,
      // correctness, and admission never depend on collection timing. The
      // cross-engine size evidence is recorded in
      // docs/measurements/2026-07-28-process-memory-retirement-rss.md.
      // Keep the newest bounded allocation rooted until the next retirement.
      keepReachable("process-memory-retirement-pressure", new ArrayBuffer(pressureBytes));
      if (collect !== undefined && retiredBytes >= COLLECTION_RETIRED_BYTES) {
        retiredBytes = 0;
        collect();
      }
      pending = false;
    }, 0);
  };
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
  chunkBytes: number = WASM_PAGE_SIZE,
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
