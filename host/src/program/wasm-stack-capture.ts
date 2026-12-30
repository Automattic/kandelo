/**
 * A program's capture of its own stack (`kandelo.stack.v1` and `.v2`,
 * docs/program-extensions.md), in the Worker that runs it.
 *
 * WHY TypeScript: only the engine can walk the stack, it gives text, and only
 * this realm can ask. `crates/wasm-debug-info` reads the text and makes the
 * packet, in the generator Worker of the computer (`program/fork-resume-service.ts`).
 */
import * as wire from "../generated/program-extensions";
import type { CapturedStack } from "./fork-resume-service";
import { checkedWasmGuestPointerOffset, type WasmGuestPointer } from "./wasm-guest-pointer";
import { checkProcessWriteRange, writeProcessBytes, type ProcessMemorySource } from "./process-memory-views";

export function captureWasmStackText(): string {
  // V8 otherwise captures only ten frames. Other engines do not expose this
  // setting. Restore the previous descriptor even when stack formatting fails.
  const descriptor = Object.getOwnPropertyDescriptor(Error, "stackTraceLimit");
  const formatter = Object.getOwnPropertyDescriptor(Error, "prepareStackTrace");
  let replacedFormatter = false;
  try {
    if (descriptor?.writable) Object.defineProperty(Error, "stackTraceLimit", { ...descriptor, value: wire.STACK_MAX_FRAMES + 16 });
    // V8 exposes native CallSites here. Tooling formatters can turn Wasm
    // locations into JS line/column text and discard the function index.
    // Request the native representation synchronously, then restore tooling.
    if (typeof (Error as ErrorConstructor & { captureStackTrace?: unknown }).captureStackTrace === "function" && (!formatter || formatter.configurable || formatter.writable)) {
      Object.defineProperty(Error, "prepareStackTrace", {
        configurable: formatter?.configurable ?? true, enumerable: formatter?.enumerable ?? false,
        writable: true, value: (_error: unknown, sites: unknown[]) => sites.map(site => `    at ${String(site)}`).join("\n"),
      });
      replacedFormatter = true;
    }
    return new Error().stack ?? "";
  } finally {
    if (replacedFormatter) {
      if (formatter) Object.defineProperty(Error, "prepareStackTrace", formatter);
      else Reflect.deleteProperty(Error, "prepareStackTrace");
    }
    if (descriptor?.writable) Object.defineProperty(Error, "stackTraceLimit", descriptor);
  }
}

/** Makes the packet of a captured stack: `ForkResumeServiceClient.namedStack`
 * for this Worker's program. */
export type NameStack = (stack: Omit<CapturedStack, "key">) => Uint8Array;

/** `version` selects the packet: 1 for `kandelo.stack.v1`, 2 for
 * `kandelo.stack.v2`. */
export function createStackCaptureImport(
  memory: ProcessMemorySource,
  ptrWidth: 4 | 8,
  name: NameStack,
  singleGuestModule: () => boolean,
  capture: () => string = captureWasmStackText,
  version: 1 | 2 = 1,
): (pointer: WasmGuestPointer, capacity: number, maximumFrames: number) => number {
  return (pointer, capacity, maximumFrames) => {
    if (!Number.isInteger(capacity) || capacity < 0 || capacity > wire.STACK_MAX_PACKET_BYTES || !Number.isInteger(maximumFrames) || maximumFrames < 1 || maximumFrames > wire.STACK_MAX_FRAMES) return wire.STACK_INVALID_ARGUMENT;
    if (capacity < wire.STACK_HEADER_BYTES) return wire.STACK_BUFFER_TOO_SMALL;
    let offset: number;
    try {
      offset = checkedWasmGuestPointerOffset(pointer, ptrWidth, "stack capture");
      checkProcessWriteRange(memory, offset, capacity);
    } catch { return wire.STACK_INVALID_ADDRESS; }
    let packet: Uint8Array;
    try {
      packet = name({ text: capture(), known: singleGuestModule(), version, capacity, maximumFrames });
    } catch { return wire.STACK_INVALID_ARGUMENT; }
    // Look at the memory again: it can grow while the packet is made.
    try {
      writeProcessBytes(memory, offset, packet);
    } catch { return wire.STACK_INVALID_ADDRESS; }
    return packet.byteLength;
  };
}
