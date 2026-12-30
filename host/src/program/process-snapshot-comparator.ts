import { SNAPSHOT_COMPARATOR_BYTES } from "../generated/process-snapshot-comparator-bytes";

// Only compiled Modules and immutable scalar metadata are retained here.
// Instances/functions and kernel/process Memory references never enter caches.

export interface ComparisonMemoryShape {
  readonly addressWidth: 4 | 8;
  readonly shared: boolean;
  readonly maximumPages: number;
}

const memoryShapes = new WeakMap<WebAssembly.Memory, ComparisonMemoryShape>();
const admittedShapes = new WeakSet<ComparisonMemoryShape>();
// Exactly 32 possible keys. Neither these keys nor compiled modules name a
// particular Memory or instance, so exited process generations are not owned.
const modules = new Map<string, WebAssembly.Module | null>();

function currentBufferShape(memory: WebAssembly.Memory): { shared: boolean; byteLength: number } {
  const { buffer } = memory;
  return { shared: !(buffer instanceof ArrayBuffer), byteLength: buffer.byteLength };
}

/** Trusted constructor/admission grant, never descriptor inference.
 * Call only with the actual self-contained Memory constructor's arguments.
 * A generic externally injected factory's request is not proof of its output.
 * Unknown descriptor metadata deliberately retains the owned-copy fallback. */
export function recordComparisonMemoryShape(
  memory: WebAssembly.Memory,
  addressWidth: 4 | 8,
  shared: boolean,
  maximumPages: number,
): void {
  const actual = currentBufferShape(memory);
  if ((addressWidth !== 4 && addressWidth !== 8) || typeof shared !== "boolean"
      || !Number.isSafeInteger(maximumPages) || maximumPages < 0
      || shared !== actual.shared || actual.byteLength / 65536 > maximumPages)
    throw new TypeError("Invalid actual comparison Memory descriptor metadata");
  const existing = memoryShapes.get(memory) as ComparisonMemoryShape | undefined;
  if (existing) {
    if (existing.addressWidth !== addressWidth || existing.shared !== shared || existing.maximumPages !== maximumPages)
      throw new TypeError("Comparison Memory descriptor metadata cannot change");
    return;
  }
  const shape = Object.freeze({ addressWidth, shared, maximumPages });
  memoryShapes.set(memory, shape);
  admittedShapes.add(shape);
}

/** Returns only the frozen scalar record, never Memory or its buffer. */
export function lookupComparisonMemoryShape(memory: WebAssembly.Memory): ComparisonMemoryShape | undefined {
  return memoryShapes.get(memory) as ComparisonMemoryShape | undefined;
}

function eligible(shape: ComparisonMemoryShape | undefined): shape is ComparisonMemoryShape {
  // Check provenance before touching properties, so a caller-supplied object
  // cannot run getters while the kernel holds a synchronous read borrow.
  if (shape === undefined || !admittedShapes.has(shape)) return false;
  return shape.maximumPages <= 65536;
}

function moduleForKey(key: string): WebAssembly.Module | undefined {
  const cached = modules.get(key) as WebAssembly.Module | null | undefined;
  if (cached !== undefined) return cached ?? undefined;
  const item = Object.getOwnPropertyDescriptor(SNAPSHOT_COMPARATOR_BYTES, key);
  if (!item || !("value" in item)) throw new TypeError("Missing generated comparator variant");
  const bytes = Uint8Array.from(item.value as readonly number[]);
  if (!WebAssembly.validate(bytes)) {
    modules.set(key, null);
    return undefined;
  }
  // A constructor failure after successful validation is not silently
  // reclassified as unavailable. The kernel owner retains truthful failures.
  const module = new WebAssembly.Module(bytes);
  modules.set(key, module);
  return module;
}

/** A compiled read-only helper, or explicit unavailable optimization.
 * Accepts only records produced by lookupComparisonMemoryShape. Modules are
 * fixed by the shape pair; actual instance construction/invocation belongs
 * to the kernel's validated private borrow and may never be cached here. */
export function getSnapshotComparatorModule(
  kernelShape: ComparisonMemoryShape | undefined,
  processShape: ComparisonMemoryShape | undefined,
): WebAssembly.Module | undefined {
  if (!eligible(kernelShape) || !eligible(processShape)) return undefined;
  const pair = `k${kernelShape.addressWidth * 8}${kernelShape.shared ? "s" : "u"}-p${processShape.addressWidth * 8}${processShape.shared ? "s" : "u"}`;
  return moduleForKey(pair + "-simd") ?? moduleForKey(pair + "-scalar");
}
