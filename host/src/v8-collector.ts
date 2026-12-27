/**
 * Running V8's garbage collector on request, on Node.
 *
 * WHY: a `WebAssembly.Memory` is freed only when the engine collects it, and
 * V8 decides when from what it has allocated since, which does not include
 * shared Wasm memory. It exposes a collector function under `--expose-gc`,
 * which Node lets a running program set. The flag is turned off again at
 * once: it is process-wide, and would give every later realm of the embedding
 * program a global `gc`.
 */
import { setFlagsFromString } from "node:v8";
import { runInNewContext } from "node:vm";

/** V8's collector for this thread's heap, or `undefined` on another engine. */
export function v8Collector(): (() => void) | undefined {
  // Bun runs JavaScriptCore behind Node's module names.
  if (process.versions.bun !== undefined) return undefined;
  try {
    setFlagsFromString("--expose-gc");
    const collect: unknown = runInNewContext("typeof gc === 'function' ? gc : undefined");
    return typeof collect === "function" ? () => void collect() : undefined;
  } finally {
    setFlagsFromString("--no-expose-gc");
  }
}
