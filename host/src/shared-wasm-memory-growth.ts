type AddressedMemory = {
  grow(delta: number | bigint): number | bigint;
};

/**
 * Synchronize a received shared Wasm memory with its backing store.
 *
 * [RUNTIME-WORKAROUND: V8-SHARED-MEMORY-GROW-MISSED-ON-RECEIPT] A Worker
 * receives a shared `WebAssembly.Memory` from another JavaScript isolate: a
 * pthread its process's, and every process and thread the kernel's. Another
 * Worker can grow that memory meanwhile. Node's V8 may then never tell the
 * receiver, whose views and instances keep the old size: `memory.fill` and
 * `memory.copy` trap past it. Asking to grow by zero pages adds no memory but
 * makes the receiving isolate refresh its view of the current length. It
 * hears of every later grow.
 *
 * Call this before creating any views or Wasm instances from a received
 * memory.
 *
 * @internal
 */
export function synchronizeReceivedSharedWasmMemory(
  memory: WebAssembly.Memory,
  ptrWidth: 4 | 8,
): void {
  // WHY: memory32's JavaScript API accepts a number page delta, while
  // memory64 requires a BigInt even when the zero delta only refreshes this
  // isolate's view. The process pointer width is already authoritative and
  // works across engines that do not expose WebAssembly.Memory.type().
  const zeroPages = ptrWidth === 8 ? 0n : 0;
  (memory as unknown as AddressedMemory).grow(zeroPages);
}
