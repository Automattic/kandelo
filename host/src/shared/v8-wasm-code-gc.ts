/**
 * Turning off V8's collector for compiled Wasm code where it can crash Node.
 *
 * WHY: V8 13 shares the small functions through which Wasm calls JavaScript
 * between all threads of a process. When one thread's collector frees such a
 * function while another replaces it, V8 frees it twice and ends the process:
 * `Check failed: jit_page_->allocations_.erase(addr) == 1`. A computer that
 * starts and ends many program Workers meets this. V8 14 has the fix, and no
 * Node 24 release does (https://github.com/nodejs/node/issues/66366).
 * Without the collector, V8 still frees a module's code with the module; it
 * keeps only code that it has replaced with a faster version.
 */
import { setFlagsFromString } from "node:v8";

let applied = false;

/** Call before starting the first Worker. The flag is process-wide. */
export function avoidWasmCodeCollectorCrash(
  versions: Readonly<Record<string, string | undefined>> = process.versions,
  setFlags: (flags: string) => void = setFlagsFromString,
): void {
  // Bun runs JavaScriptCore behind Node's module names.
  if (applied || versions.bun !== undefined || !versions.v8?.startsWith("13.")) return;
  applied = true;
  setFlags("--no-wasm-code-gc");
}
