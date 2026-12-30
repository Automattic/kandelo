import { instantiateOnProcessMemory } from "./instance-memory-size";
import { noteProcessMemoryInstance } from "./wasm-instance-retention";

/**
 * Fill a range of a shared Wasm memory at memset speed.
 *
 * V8 fills a SharedArrayBuffer-backed `Uint8Array` at roughly 3 GB/s
 * (about 300 us per MiB in Chromium and Node), while Wasm `memory.fill` on
 * the same memory runs at about 5 us per MiB. WebKit and SpiderMonkey fill
 * both ways at similar speed. Large fills therefore go through one tiny Wasm
 * instance per memory. Callers keep their own bounds checks; this helper only
 * changes how the bytes are written.
 */

/** Source of {@link MEMORY_FILL32_WASM}; `memory-fill.test.ts` checks the bytes. */
export const MEMORY_FILL32_WAT =
  '(module (import "m" "m" (memory 0 65536 shared))'
  + ' (func (export "fill") (param i32 i32 i32)'
  + ' local.get 0 local.get 2 local.get 1 memory.fill))';

export const MEMORY_FILL32_WASM = new Uint8Array([
  0, 97, 115, 109, 1, 0, 0, 0, 1, 7, 1, 96, 3, 127, 127, 127, 0, 2, 11, 1, 1,
  109, 1, 109, 2, 3, 0, 128, 128, 4, 3, 2, 1, 0, 7, 8, 1, 4, 102, 105, 108, 108,
  0, 0, 10, 13, 1, 11, 0, 32, 0, 32, 2, 32, 1, 252, 11, 0, 11,
]);

/** Below this size a typed-array fill costs less than the Wasm call. */
const WASM_FILL_MIN_BYTES = 4096;

type Fill = (address: number, length: number, value: number) => void;

let fill32Module: WebAssembly.Module | null | undefined;
const fillers = new WeakMap<WebAssembly.Memory, Fill | null>();

function fillerFor(memory: WebAssembly.Memory): Fill | null {
  const cached = fillers.get(memory);
  if (cached !== undefined) return cached;
  let filler: Fill | null = null;
  try {
    const module = fill32Module ??= new WebAssembly.Module(MEMORY_FILL32_WASM);
    // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-STALE-INSTANCE-SIZE]
    // Its memory.fill would trap on pages the process mapped meanwhile.
    const instance = instantiateOnProcessMemory(memory, 4,
      () => new WebAssembly.Instance(module, { m: { m: memory } }));
    // [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN] The
    // helper imports the memory like any other instance on it.
    noteProcessMemoryInstance(instance, () => fillers.delete(memory));
    filler = instance.exports.fill as Fill;
  } catch {
    // Non-shared and memory64 memories do not link against the shared
    // wasm32 import; a missing engine feature fails compilation. Both keep
    // the typed-array fill.
    if (fill32Module === undefined) fill32Module = null;
  }
  fillers.set(memory, filler);
  return filler;
}

/**
 * Fill `length` bytes at `address`, already checked against the memory.
 * `buffer` is the caller's already obtained view source for the fallback.
 */
export function fillMemoryBytes(
  memory: WebAssembly.Memory,
  address: number,
  length: number,
  value: number,
  buffer: ArrayBufferLike = memory.buffer,
): void {
  if (length >= WASM_FILL_MIN_BYTES && fill32Module !== null) {
    const filler = fillerFor(memory);
    if (filler) {
      filler(address, length, value);
      return;
    }
  }
  new Uint8Array(buffer, address, length).fill(value);
}
