/**
 * Capacity-carrying views of kernel-owned WebAssembly scratch allocations.
 *
 * A pointer being inside WebAssembly.Memory proves only that the host can
 * address those bytes. It does not prove that the allocator gave those bytes
 * to this caller. Keep the allocation's capacity beside its pointer and check
 * both facts independently for every transfer.
 */

import {
  checkedWasmGuestPointerOffset,
} from "./wasm-guest-pointer";
import {
  invokeKernelEntryScopedOperation,
  type KernelVoidIngressScope,
  validatedKernelEntryCallable,
  validateKernelEntryMemoryOwnership,
  validateKernelEntryGatedInstance,
  validateKernelScratchAllocatorOwnership,
} from "./kernel-entry-gate";

export type WasmPointer = number | bigint;
export type WasmPointerWidth = 4 | 8;

const WASM32_MAX_POINTER = 0xffff_ffff;
const HOST_MAX_SAFE_INTEGER = Number.MAX_SAFE_INTEGER;
/**
 * Kernel exports that may borrow one active scratch lease.
 *
 * WHY: not every export that takes a pointer may use a lease. Each of these was
 * read: it uses or copies the bytes before it returns, and keeps no pointer.
 * Adding a name requires the same review and an entry in the table below.
 *
 * @internal Exported only for the Rust/host semantic-role drift contract.
 */
export const KERNEL_SCRATCH_EXPORT_NAMES = Object.freeze([
  "kernel_disk_name",
  "kernel_drain_wait_completions",
  "kernel_exec_linked_libraries",
  "kernel_exec_request_read",
  "kernel_exec_request_resolve_image",
  "kernel_exec_target_content_identity",
  "kernel_exec_target_layout",
  "kernel_exec_target_read",
  "kernel_fork_launch",
  "kernel_get_process_exec_generation",
  "kernel_channel_request",
  "kernel_rootfs_stat_lease",
  "kernel_host_program_layout",
  "kernel_host_request_read",
  "kernel_host_request_write",
  "kernel_machine_answer",
  "kernel_machine_request",
  "kernel_link_closed",
  "kernel_link_frame",
  "kernel_inject_datagram",
  "kernel_kgpu_complete",
  "kernel_kgpu_drain",
  "kernel_kgpu_readback",
  "kernel_memory_group_snapshot",
  "kernel_memory_group_storage_action",
  "kernel_group_place_open",
  "kernel_group_place_reserve",
  "kernel_program_report",
  "kernel_start",
  "kernel_memory_group_storage_snapshot",
  "kernel_process_attach_exe_handle",
  "kernel_process_attach_exe_path",
  "kernel_program_take_memory",
  "kernel_pty_master_read",
  "kernel_reap_job",
  "kernel_resolve_data",
  "kernel_rootfs_set_foreign_mount_roots",
  "kernel_rootfs_storage_digest",
  "kernel_rootfs_inspect_file_version",
  "kernel_library_variant_admit",
  "kernel_session_snapshot",
  "kernel_syscall_history",
  "kernel_take_device_notices",
] as const);

export type KernelScratchExportName =
  (typeof KERNEL_SCRATCH_EXPORT_NAMES)[number];

declare const kernelScratchExportPointerBrand: unique symbol;

/**
 * Opaque relative range substituted with a primitive pointer only inside the
 * exact bound WebAssembly export call.
 */
export interface KernelScratchExportPointer {
  readonly [kernelScratchExportPointerBrand]: never;
}

export type KernelScratchExportArguments = readonly (number | bigint | KernelScratchExportPointer)[];

interface KernelScratchExportPointerRecord {
  readonly lease: ActiveKernelScratchLease;
  readonly offset: number;
  readonly length: number;
}

const kernelScratchExportPointers = new WeakMap<
  object,
  KernelScratchExportPointerRecord
>();

type KernelScratchExportFunction = (...args: never[]) => unknown;
interface KernelScratchExportBinding {
  readonly call: KernelScratchExportFunction;
  readonly argumentCount: number;
  readonly instance: WebAssembly.Instance;
}
type KernelScratchExportSnapshot = Readonly<
  Partial<Record<KernelScratchExportName, KernelScratchExportBinding>>
>;

/**
 * Where each export takes a pointer. The number of bytes it may use follows as
 * the next argument.
 *
 * @internal Exported only for the Rust/host semantic-role drift contract.
 */
export const KERNEL_SCRATCH_POINTER_ARGUMENTS: Readonly<Record<KernelScratchExportName, readonly number[]>> = {
  kernel_disk_name: [1],
  kernel_drain_wait_completions: [0],
  kernel_exec_linked_libraries: [3],
  kernel_exec_request_read: [4],
  kernel_exec_request_resolve_image: [2],
  kernel_exec_target_content_identity: [2],
  kernel_exec_target_layout: [4],
  kernel_exec_target_read: [3],
  kernel_fork_launch: [1],
  kernel_get_process_exec_generation: [1],
  kernel_channel_request: [0],
  kernel_rootfs_stat_lease: [0],
  kernel_host_program_layout: [3],
  kernel_host_request_read: [1],
  kernel_host_request_write: [1],
  kernel_machine_answer: [1],
  kernel_machine_request: [2],
  kernel_link_closed: [1],
  kernel_link_frame: [2],
  kernel_inject_datagram: [11],
  kernel_kgpu_complete: [1],
  kernel_kgpu_drain: [1],
  kernel_kgpu_readback: [7],
  kernel_memory_group_snapshot: [1],
  kernel_memory_group_storage_action: [0, 5],
  kernel_group_place_open: [1],
  kernel_group_place_reserve: [5],
  kernel_program_report: [0, 2],
  kernel_start: [1],
  kernel_memory_group_storage_snapshot: [1],
  kernel_process_attach_exe_handle: [2],
  kernel_process_attach_exe_path: [1],
  kernel_program_take_memory: [4],
  kernel_pty_master_read: [1],
  kernel_reap_job: [0],
  kernel_resolve_data: [1],
  kernel_rootfs_set_foreign_mount_roots: [0],
  kernel_rootfs_storage_digest: [1],
  kernel_rootfs_inspect_file_version: [0],
  kernel_library_variant_admit: [0],
  kernel_session_snapshot: [0],
  kernel_syscall_history: [1],
  kernel_take_device_notices: [0],
};

function snapshotKernelScratchExports(
  instance: WebAssembly.Instance,
  memory: WebAssembly.Memory,
  label: string,
  expectedAllocator?: KernelScratchAllocator,
  allocatorInstance: WebAssembly.Instance = instance,
): KernelScratchExportSnapshot {
  try {
    validateKernelEntryMemoryOwnership(instance, memory);
  } catch {
    throw new KernelScratchError(
      `${label} export binding does not own the supplied WebAssembly.Memory`,
    );
  }
  if (expectedAllocator !== undefined) {
    try {
      validateKernelScratchAllocatorOwnership(
        instance,
        allocatorInstance,
        expectedAllocator,
      );
    } catch {
      throw new KernelScratchError(
        `${label} allocator is not the bound instance's kernel allocator`,
      );
    }
  }
  const snapshot = Object.create(null) as Partial<
    Record<KernelScratchExportName, KernelScratchExportBinding>
  >;
  for (let index = 0; index < KERNEL_SCRATCH_EXPORT_NAMES.length; index++) {
    const name = KERNEL_SCRATCH_EXPORT_NAMES[index];
    const binding = validatedKernelEntryCallable(instance, name);
    if (binding !== undefined) {
      snapshot[name] = Object.freeze({
        call: binding.call as KernelScratchExportFunction,
        argumentCount: binding.argumentCount,
        instance,
      });
    }
  }
  return Object.freeze(snapshot);
}

export class KernelScratchError extends Error {
  constructor(
    message: string,
    readonly errno = 14,
  ) {
    super(message);
    this.name = "KernelScratchError";
  }
}

export interface CheckedMemoryRange {
  pointer: number;
  length: number;
  end: number;
}

/** The bytes of `value` as a plain Uint8Array. A subclass such as Node's Buffer
 * changes what methods like `slice` do. */
export function plainUint8Array(value: Uint8Array, field: string): Uint8Array {
  if (!ArrayBuffer.isView(value)) throw new KernelScratchError(`${field} is not a Uint8Array`);
  return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
}

function exactNonNegativeInteger(
  value: number | bigint,
  field: string,
  suffix = "",
): number {
  if (typeof value === "bigint") {
    if (value < 0n || value > BigInt(HOST_MAX_SAFE_INTEGER)) {
      throw new KernelScratchError(
        `${field}${suffix} is not losslessly representable as a host memory index`,
      );
    }
    return Number(value);
  }
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new KernelScratchError(
      `${field}${suffix} must be a non-negative safe integer`,
    );
  }
  return value;
}

function exactPointer(
  value: WasmPointer,
  pointerWidth: WasmPointerWidth,
  field: string,
  suffix = "",
): number {
  if (pointerWidth !== 4 && pointerWidth !== 8) {
    throw new KernelScratchError(
      `${field}${suffix} pointer width must be exactly 4 or 8`,
    );
  }
  const pointer = exactNonNegativeInteger(value, field, suffix);
  if (pointerWidth === 4 && pointer > WASM32_MAX_POINTER) {
    throw new KernelScratchError(`${field}${suffix} does not fit a wasm32 pointer`);
  }
  return pointer;
}

/**
 * Normalize a raw `usize` returned by a kernel Wasm export.
 *
 * WebAssembly exposes an i32 result to JavaScript as a signed number even
 * though a wasm32 pointer uses the same 32 bits as an unsigned address. Keep
 * this normalization confined to allocator/export results: caller-supplied
 * negative pointers remain invalid everywhere else.
 */
export function checkedKernelExportPointer(
  value: WasmPointer,
  pointerWidth: WasmPointerWidth,
  field: string,
): number {
  if (pointerWidth === 4 && typeof value === "number" && value < 0) {
    if (!Number.isInteger(value) || value < -0x8000_0000) {
      throw new KernelScratchError(
        `${field} is not a valid wasm32 export result`,
      );
    }
    return exactPointer(value + 0x1_0000_0000, pointerWidth, field);
  }
  return exactPointer(value, pointerWidth, field);
}

export function checkedWasmPointer(
  value: WasmPointer,
  pointerWidth: WasmPointerWidth,
  field: string,
): number {
  return exactPointer(value, pointerWidth, field);
}

/**
 * Validate a half-open address range against a guest pointer domain.
 *
 * This is deliberately separate from `checkedMemoryRange`: address-space
 * reservations may precede `memory.grow`, while a host byte transfer must
 * additionally fit the current Memory buffer. Length is pointer-sized because
 * the kernel reservation ABI transports it as `usize`.
 */
export function checkedWasmAddressRange(
  pointerValue: WasmPointer,
  lengthValue: WasmPointer,
  pointerWidth: WasmPointerWidth,
  field: string,
): CheckedMemoryRange {
  const pointer = checkedWasmPointer(
    pointerValue,
    pointerWidth,
    `${field} pointer`,
  );
  const length = checkedWasmPointer(
    lengthValue,
    pointerWidth,
    `${field} length`,
  );
  const end = pointer + length;
  const exclusiveLimit = pointerWidth === 4
    ? 0x1_0000_0000
    : HOST_MAX_SAFE_INTEGER;
  if (
    !Number.isSafeInteger(end)
    || end < pointer
    || end > exclusiveLimit
  ) {
    throw new KernelScratchError(
      `${field} is outside the wasm${pointerWidth * 8} address range`,
    );
  }
  return { pointer, length, end };
}

function checkedRangeEnd(
  pointer: number,
  length: number,
  limit: number,
  field: string,
): number {
  if (!Number.isSafeInteger(limit) || limit < 0) {
    throw new KernelScratchError(`${field} has an invalid range limit`);
  }
  const end = pointer + length;
  if (!Number.isSafeInteger(end) || end < pointer || end > limit) {
    throw new KernelScratchError(`${field} is outside its owned range`);
  }
  return end;
}

function checkedRange(
  pointer: number,
  length: number,
  limit: number,
  field: string,
): CheckedMemoryRange {
  return { pointer, length, end: checkedRangeEnd(pointer, length, limit, field) };
}

/**
 * Validate a pointer/length pair against the current WebAssembly.Memory
 * buffer.
 *
 * Wasm linear-memory address zero is caller-addressable, even though a zero
 * returned by a kernel allocator means allocation failure. Keep that
 * distinction explicit at the call site instead of teaching range checks that
 * every address zero is a failed allocation.
 */
export function checkedMemoryRange(
  memory: WebAssembly.Memory,
  pointerValue: WasmPointer,
  lengthValue: number | bigint,
  pointerWidth: WasmPointerWidth,
  field: string,
  allowAddressZero = false,
): CheckedMemoryRange {
  // WHY: retain exact diagnostics, but build their labels only on failure.
  // Successful scalar range checks should not allocate diagnostic strings.
  const pointer = exactPointer(pointerValue, pointerWidth, field, " pointer");
  const length = exactNonNegativeInteger(lengthValue, field, " length");
  if (!allowAddressZero && pointer === 0 && length !== 0) {
    throw new KernelScratchError(`${field} uses a null pointer`);
  }
  return checkedRange(pointer, length, memory.buffer.byteLength, field);
}

/**
 * Validate a raw pointer delivered by a WebAssembly import.
 *
 * Unlike already-normalized channel values, a memory32 pointer reaches
 * JavaScript as a signed i32. Normalize those exact bits first, then perform
 * the ordinary null, length, overflow, and current-memory checks.
 */
export function checkedWasmImportMemoryRange(
  memory: WebAssembly.Memory,
  pointerValue: WasmPointer,
  lengthValue: number | bigint,
  pointerWidth: WasmPointerWidth,
  field: string,
  allowAddressZero = false,
): CheckedMemoryRange {
  let pointer: number;
  try {
    pointer = checkedWasmGuestPointerOffset(
      pointerValue,
      pointerWidth,
      `${field} pointer`,
    );
  } catch (error) {
    throw new KernelScratchError(
      `${field} has an invalid raw WebAssembly pointer: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  }
  return checkedMemoryRange(
    memory,
    pointer,
    lengthValue,
    pointerWidth,
    field,
    allowAddressZero,
  );
}

export type KernelScratchAllocator = (capacity: number) => WasmPointer;

export interface KernelScratchLease {
  /**
   * Describe one owned range for substitution into a reviewed kernel export.
   *
   * The returned token contains no readable address and is valid only for the
   * lease that created it.
   */
  exportPointer(offset: number, length: number): KernelScratchExportPointer;
  /**
   * Invoke one reviewed pointer-borrowing export without exposing a primitive
   * allocation address to caller code.
   */
  invokeKernelExport(
    name: KernelScratchExportName,
    args: KernelScratchExportArguments,
  ): number;
  /**
   * Invoke after validating every argument, then consume one exact opaque
   * void-ingress token immediately before the genuine gated export.
   */
  invokeKernelExportScoped(
    scope: KernelVoidIngressScope,
    name: KernelScratchExportName,
    args: KernelScratchExportArguments,
  ): number;
  copyFrom(
    source: Uint8Array,
    destinationOffset?: number,
    sourceOffset?: number,
    length?: number,
  ): void;
  copyOut(sourceOffset: number, length: number): Uint8Array<ArrayBuffer>;
}

/** What a region lends to a lease. All of it throws once the lease has ended. */
interface LentScratch {
  readonly label: string;
  readonly pointerWidth: WasmPointerWidth;
  readonly kernelExports: KernelScratchExportSnapshot | null;
  /** The tokens that the lease gave out. They end with it. */
  readonly pointers: KernelScratchExportPointer[];
  assertActive(): void;
  /** A range of the allocation, which also lies in the memory as it is now. */
  ownedRange(offset: number, length: number): CheckedMemoryRange;
  currentMemoryBuffer(): ArrayBufferLike;
}

/**
 * A synchronous lease is the only way to read or write the allocation. Every
 * transfer is a copy, so nothing that a caller keeps reaches these bytes later.
 */
class ActiveKernelScratchLease implements KernelScratchLease {
  readonly #lent: LentScratch;
  #invokingKernelExport = false;

  constructor(lent: LentScratch) {
    this.#lent = lent;
    Object.freeze(this);
  }

  #assertUsable(): void {
    this.#lent.assertActive();
    if (this.#invokingKernelExport) {
      // WHY: WebAssembly exports can call back into JavaScript imports before
      // returning. Sealing every escaped lease wrapper prevents reentrant host
      // code from observing or replacing the bytes Rust is currently
      // borrowing.
      throw new KernelScratchError(`${this.#lent.label} lease is sealed during its kernel export`);
    }
  }

  /** The bytes of a range, only of it. */
  #view(offset: number, length: number): Uint8Array {
    this.#assertUsable();
    const range = this.#lent.ownedRange(offset, length);
    return new Uint8Array(this.#lent.currentMemoryBuffer(), range.pointer, range.length);
  }

  exportPointer(offset: number, length: number): KernelScratchExportPointer {
    this.#assertUsable();
    this.#lent.ownedRange(offset, length);
    const pointer = Object.freeze(Object.create(null) as object) as KernelScratchExportPointer;
    kernelScratchExportPointers.set(pointer, { lease: this, offset, length });
    this.#lent.pointers.push(pointer);
    return pointer;
  }

  invokeKernelExport(name: KernelScratchExportName, args: KernelScratchExportArguments): number {
    return this.#invokeKernelExport(undefined, name, args);
  }

  invokeKernelExportScoped(
    scope: KernelVoidIngressScope,
    name: KernelScratchExportName,
    args: KernelScratchExportArguments,
  ): number {
    return this.#invokeKernelExport(scope, name, args);
  }

  #invokeKernelExport(
    scope: KernelVoidIngressScope | undefined,
    name: KernelScratchExportName,
    args: KernelScratchExportArguments,
  ): number {
    this.#assertUsable();
    const { label, pointerWidth, kernelExports } = this.#lent;
    if (!Object.hasOwn(KERNEL_SCRATCH_POINTER_ARGUMENTS, name)) {
      throw new KernelScratchError(`${label} kernel export is not approved for scratch borrowing`);
    }
    const pointers = KERNEL_SCRATCH_POINTER_ARGUMENTS[name];
    const kernelExport = kernelExports?.[name];
    if (kernelExport === undefined) {
      throw new KernelScratchError(`${label} kernel export ${name} is unavailable`);
    }
    const what = `${label} kernel export ${name}`;
    this.#invokingKernelExport = true;
    try {
      if (args.length !== kernelExport.argumentCount) {
        throw new KernelScratchError(
          `${what} expects ${kernelExport.argumentCount} arguments, received ${args.length}`);
      }
      const borrowed: { index: number; range: CheckedMemoryRange }[] = [];
      const converted = args.map((argument, index): number | bigint => {
        if (!pointers.includes(index)) {
          if (typeof argument === "object") {
            throw new KernelScratchError(`${what} argument ${index} must be a primitive scalar`);
          }
          return argument;
        }
        const record = typeof argument === "object" ? kernelScratchExportPointers.get(argument) : undefined;
        if (record === undefined) {
          throw new KernelScratchError(`${what} pointer argument ${index} must be an owned range token`);
        }
        if (record.lease !== this) {
          throw new KernelScratchError(`${label} kernel export received a pointer from another lease`);
        }
        const range = this.#lent.ownedRange(record.offset, record.length);
        if (borrowed.some(({ range: prior }) => range.length !== 0 && prior.length !== 0
          && range.pointer < prior.end && prior.pointer < range.end)) {
          throw new KernelScratchError(`${what} has overlapping borrowed pointer ranges`);
        }
        borrowed.push({ index, range });
        return pointerWidth === 4 ? range.pointer : BigInt(range.pointer);
      });
      // WHY: every approved export takes the number of bytes right after the
      // pointer. A borrow of one byte must not become a longer Rust slice.
      for (const { index, range } of borrowed) {
        const declared = Number(converted[index + 1]);
        if (declared !== range.length) {
          throw new KernelScratchError(
            `${what} pointer argument ${index} declares ${declared} bytes but borrows ${range.length}`);
        }
      }
      // WHY: the snapshot retains either the genuine raw Wasm function or the
      // exact registered façade wrapper. The latter re-enters through its
      // private gate without exposing that gate or a raw invocation closure
      // to the scratch layer.
      const invoke = () => (kernelExport.call as (...args: unknown[]) => unknown)(...converted);
      const result = scope === undefined
        ? invoke()
        : invokeKernelEntryScopedOperation(scope, kernelExport.instance, invoke);
      if (typeof result !== "number") throw new KernelScratchError(`${what} returned a non-number`);
      return result;
    } finally {
      this.#invokingKernelExport = false;
    }
  }

  copyFrom(source: Uint8Array, destinationOffset = 0, sourceOffset = 0, length?: number): void {
    const { label } = this.#lent;
    const from = exactNonNegativeInteger(sourceOffset, `${label} source offset`);
    const count = exactNonNegativeInteger(length ?? source.byteLength - from, `${label} copy length`);
    checkedRange(from, count, source.byteLength, `${label} source`);
    this.#view(destinationOffset, count).set(new Uint8Array(source.buffer, source.byteOffset + from, count));
  }

  copyOut(sourceOffset: number, length: number): Uint8Array<ArrayBuffer> {
    // Not `slice`, which would copy into memory that is shared, too.
    return new Uint8Array(this.#view(sourceOffset, length));
  }
}

export interface KernelScratchRegion {
  readonly capacity: number;
  withLease<T>(operation: (scratch: KernelScratchLease) => T): T;
}

interface OwnedKernelScratchRegionOwnership {
  readonly memory: WebAssembly.Memory;
  readonly pointerWidth: WasmPointerWidth;
  readonly instance: WebAssembly.Instance | null;
}

const ownedKernelScratchRegionOwnerships =
  new WeakMap<object, OwnedKernelScratchRegionOwnership>();

/**
 * Pointer plus declared capacity for one kernel-owned allocation. Only
 * {@link allocateKernelScratchRegion} makes one, from the kernel's allocator.
 */
class OwnedKernelScratchRegion implements KernelScratchRegion {
  #activeLeaseToken: object | null = null;
  readonly #memory: WebAssembly.Memory;
  readonly #pointer: number;
  readonly #capacity: number;
  readonly #pointerWidth: WasmPointerWidth;
  readonly #label: string;
  readonly #kernelExports: KernelScratchExportSnapshot | null;

  constructor(
    memory: WebAssembly.Memory,
    pointer: number,
    capacity: number,
    pointerWidth: WasmPointerWidth,
    label: string,
    kernelExports: KernelScratchExportSnapshot | null,
  ) {
    this.#memory = memory;
    this.#pointer = pointer;
    this.#capacity = capacity;
    this.#pointerWidth = pointerWidth;
    this.#label = label;
    this.#kernelExports = kernelExports;
    Object.freeze(this);
  }

  get capacity(): number {
    return this.#capacity;
  }

  withLease<T>(operation: (scratch: KernelScratchLease) => T): T {
    if (this.#activeLeaseToken !== null) {
      throw new KernelScratchError(`${this.#label} is already in use`);
    }
    const token = {};
    const pointers: KernelScratchExportPointer[] = [];
    this.#activeLeaseToken = token;
    const assertActive = () => {
      if (this.#activeLeaseToken !== token) {
        throw new KernelScratchError(`${this.#label} lease is no longer active`);
      }
    };
    let result: T;
    try {
      result = operation(new ActiveKernelScratchLease({
        label: this.#label,
        pointerWidth: this.#pointerWidth,
        kernelExports: this.#kernelExports,
        pointers,
        assertActive,
        ownedRange: (offsetValue, lengthValue) => {
          assertActive();
          const offset = exactNonNegativeInteger(offsetValue, this.#label, " offset");
          const length = exactNonNegativeInteger(lengthValue, this.#label, " length");
          checkedRangeEnd(offset, length, this.#capacity, this.#label);
          // Growth replaces the buffer, so the memory is looked at each time.
          return checkedMemoryRange(this.#memory, this.#pointer + offset, length, this.#pointerWidth, this.#label);
        },
        currentMemoryBuffer: () => {
          assertActive();
          return this.#memory.buffer;
        },
      }));
    } finally {
      this.#activeLeaseToken = null;
      // WHY: a system call or more can need a lease. Do not leave thousands of
      // dead records in the weak map for the collector to find.
      for (const pointer of pointers) kernelScratchExportPointers.delete(pointer);
    }
    if (typeof (result as { then?: unknown } | null | undefined)?.then === "function") {
      // WHY: what waits could go on after a second operation has replaced the
      // shared bytes.
      throw new KernelScratchError(`${this.#label} leases must remain synchronous`);
    }
    return result;
  }
}

export function allocateKernelScratchRegion(
  memory: WebAssembly.Memory,
  allocator: KernelScratchAllocator,
  capacity: number,
  pointerWidth: WasmPointerWidth,
  label: string,
  kernelInstance?: WebAssembly.Instance,
  allocatorInstance?: WebAssembly.Instance,
): KernelScratchRegion {
  if (pointerWidth !== 4 && pointerWidth !== 8) {
    throw new KernelScratchError(`${label} pointer width must be exactly 4 or 8`);
  }
  const kernelExports = kernelInstance === undefined
    ? null
    : snapshotKernelScratchExports(kernelInstance, memory, label, allocator, allocatorInstance);
  exactNonNegativeInteger(capacity, `${label} capacity`);
  if (capacity === 0) {
    throw new KernelScratchError(`${label} capacity must be positive`);
  }
  if (capacity > 0xffff_ffff) {
    throw new KernelScratchError(`${label} capacity does not fit kernel_alloc_scratch's u32 size`);
  }
  const pointer = checkedKernelExportPointer(allocator(capacity), pointerWidth, `${label} allocation`);
  if (pointer === 0) {
    throw new KernelScratchError(`${label} allocation failed`);
  }
  checkedMemoryRange(memory, pointer, capacity, pointerWidth, label);
  const region = new OwnedKernelScratchRegion(memory, pointer, capacity, pointerWidth, label, kernelExports);
  ownedKernelScratchRegionOwnerships.set(region, { memory, pointerWidth, instance: kernelInstance ?? null });
  return region;
}

/**
 * @internal Validate a borrowed region without exposing its pointer.
 *
 * WHY: `KernelScratchRegion` is intentionally structural for callers, so a
 * shape check cannot prove allocator ownership. The module-private WeakMap
 * records the exact genuine instance, Memory, and entry-gate generation at
 * factory time.
 */
export function validateKernelScratchRegionOwnership(
  region: KernelScratchRegion,
  instance: WebAssembly.Instance,
  label: string,
): {
  readonly region: KernelScratchRegion;
  readonly memory: WebAssembly.Memory;
  readonly pointerWidth: WasmPointerWidth;
} {
  const ownership = ownedKernelScratchRegionOwnerships.get(region);
  if (ownership === undefined) {
    throw new KernelScratchError(
      `${label} is not an allocator-created kernel scratch region`,
    );
  }
  try {
    validateKernelEntryGatedInstance(instance);
  } catch {
    throw new KernelScratchError(
      `${label} instance is not a registered gated kernel generation`,
    );
  }
  if (ownership.instance !== instance) {
    throw new KernelScratchError(
      `${label} belongs to a different kernel generation`,
    );
  }
  return Object.freeze({
    region,
    memory: ownership.memory,
    pointerWidth: ownership.pointerWidth,
  });
}
