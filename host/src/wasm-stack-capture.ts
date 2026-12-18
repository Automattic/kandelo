/** Synchronous capture in the executing process worker, with no trace-ID cache. */
import * as wire from "./generated/program-extensions";
import type { ProgramBytes } from "./program-bytes";
import { checkedWasmGuestPointerOffset, type WasmGuestPointer } from "./wasm-guest-pointer";
import { WasmDebugInfo, type SourceLocation } from "./wasm-debug-info";
import { checkProcessWriteRange, writeProcessBytes, type ProcessMemorySource } from "./process-memory-views";

const encoder = new TextEncoder();
const MAX_STACK_CHARACTERS = 64 * 1024;
export interface WasmStackFrame { index: number; pc?: number; name?: string }

export function parseWasmStack(stack: string, maximum: number): { frames: WasmStackFrame[]; truncated: boolean } {
  const frames: WasmStackFrame[] = [];
  let truncated = stack.length > MAX_STACK_CHARACTERS;
  for (const line of stack.slice(0, MAX_STACK_CHARACTERS).split("\n")) {
    // Match the final engine location, never a location-looking substring in
    // an untrusted Wasm function name. WebKit's ordinary stacks omit the PC.
    const match = /(?:^|[:@])wasm-function\[(\d+)\](?::0x([0-9a-fA-F]+))?\)?\s*$/.exec(line);
    if (!match || !(line.trimStart().startsWith("at ") || line.includes("@"))) continue;
    const index = Number(match[1]);
    const pc = match[2] === undefined ? undefined : Number.parseInt(match[2], 16);
    if (!Number.isInteger(index) || index < 0 || index > 0xffffffff || (pc !== undefined && !Number.isSafeInteger(pc))) continue;
    if (frames.length === maximum) { truncated = true; break; }
    const name = line.includes("@") ? line.slice(0, line.indexOf("@"))
      : /^\s*at (.*?) \(/.exec(line)?.[1];
    frames.push({ index, pc, name: name?.trim() || undefined });
  }
  return { frames, truncated };
}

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

interface StackRecord { name?: string; location?: SourceLocation; inlined: boolean }

/**
 * The records one engine frame becomes. Version 1 writes the frame alone at
 * its innermost source position. Version 2 writes each function inlined at
 * the PC first, innermost first and flagged inlined, then the frame's own
 * function at the call into the first of them. An inlined function's name is
 * only its debug-map name: the engine's text names the enclosing function.
 */
function stackRecords(
  version: 1 | 2,
  frame: WasmStackFrame,
  resolved: ReturnType<WasmDebugInfo["resolve"]>,
): StackRecord[] {
  const name = resolved?.name ?? frame.name;
  if (version === 1 || !resolved?.frames) return [{ name, location: resolved?.location, inlined: false }];
  return resolved.frames.map(entry => entry.inlined
    ? { name: entry.name, location: entry.location, inlined: true }
    : { name, location: entry.location, inlined: false });
}

/**
 * All state, metadata, memory access and capture remain in this worker.
 * `version` selects the packet: 1 for `kandelo.stack.v1`, 2 for
 * `kandelo.stack.v2` (docs/program-extensions.md).
 */
export function createStackCaptureImport(
  memory: ProcessMemorySource,
  ptrWidth: 4 | 8,
  programBytes: ProgramBytes | (() => ProgramBytes),
  singleGuestModule: () => boolean,
  capture: () => string = captureWasmStackText,
  version: 1 | 2 = 1,
): (pointer: WasmGuestPointer, capacity: number, maximumFrames: number) => number {
  let metadata: WasmDebugInfo | undefined;
  return (pointer, capacity, maximumFrames) => {
    if (!Number.isInteger(capacity) || capacity < 0 || capacity > wire.STACK_MAX_PACKET_BYTES || !Number.isInteger(maximumFrames) || maximumFrames < 1 || maximumFrames > wire.STACK_MAX_FRAMES) return wire.STACK_INVALID_ARGUMENT;
    if (capacity < wire.STACK_HEADER_BYTES) return wire.STACK_BUFFER_TOO_SMALL;
    let offset: number;
    try {
      offset = checkedWasmGuestPointerOffset(pointer, ptrWidth, "stack capture");
      checkProcessWriteRange(memory, offset, capacity);
    } catch { return wire.STACK_INVALID_ADDRESS; }
    let frames: ReturnType<typeof parseWasmStack>;
    let known: boolean;
    try {
      known = singleGuestModule();
      if (known) metadata ??= new WasmDebugInfo(typeof programBytes === "function" ? programBytes() : programBytes);
      // Every engine frame is at least one record, so no more are needed.
      frames = parseWasmStack(capture(), maximumFrames);
    } catch { return wire.STACK_INVALID_ARGUMENT; }

    const packet = new Uint8Array(capacity);
    const view = new DataView(packet.buffer);
    let used = wire.STACK_HEADER_BYTES as number;
    let count = 0;
    let flags = frames.truncated ? wire.STACK_FLAG_TRUNCATED as number : 0;
    if (!known) flags |= wire.STACK_FLAG_MODULE_UNRESOLVED;
    else packet.set(metadata!.sha256, wire.STACK_MODULE_HASH_OFFSET);
    const nameBuffer = new Uint8Array(wire.STACK_MAX_NAME_BYTES);
    for (const frame of frames.frames) {
      const resolved = known ? metadata!.resolve(frame.index, frame.pc) : undefined;
      if (!resolved) flags |= wire.STACK_FLAG_MODULE_UNRESOLVED;
      const records = stackRecords(version, frame, resolved);
      // An engine frame's records are written together or not at all.
      if (count + records.length > maximumFrames) { flags |= wire.STACK_FLAG_TRUNCATED; break; }
      let nameFlags = 0;
      const encoded = records.map(record => {
        const name = record.name === undefined ? new Uint8Array() : (() => {
          const result = encoder.encodeInto(record.name, nameBuffer);
          if (result.read !== record.name.length) nameFlags |= wire.STACK_FLAG_TRUNCATED;
          return nameBuffer.slice(0, result.written);
        })();
        const file = record.location ? encoder.encode(record.location.file) : new Uint8Array();
        return { record, name, file, length: wire.STACK_FRAME_HEADER_BYTES + name.length + file.length };
      });
      const length = encoded.reduce((total, entry) => total + entry.length, 0);
      if (length > capacity - used) { flags |= wire.STACK_FLAG_TRUNCATED; break; }
      flags |= nameFlags;
      for (const { record, name, file, length } of encoded) {
        let frameFlags = resolved ? wire.STACK_FRAME_MODULE_KNOWN as number : 0;
        if (frame.pc !== undefined) frameFlags |= wire.STACK_FRAME_HAS_PC;
        if (name.length) frameFlags |= wire.STACK_FRAME_HAS_NAME;
        if (record.location) frameFlags |= wire.STACK_FRAME_HAS_SOURCE;
        if (record.inlined) frameFlags |= wire.STACK2_FRAME_INLINED;
        view.setUint32(used, frame.index, true);
        view.setUint32(used + wire.STACK_FRAME_FLAGS_OFFSET, frameFlags, true);
        view.setBigUint64(used + wire.STACK_FRAME_PC_OFFSET, BigInt(frame.pc ?? 0), true);
        view.setUint32(used + wire.STACK_FRAME_LINE_OFFSET, record.location?.line ?? 0, true);
        view.setUint32(used + wire.STACK_FRAME_COLUMN_OFFSET, record.location?.column ?? 0, true);
        view.setUint32(used + wire.STACK_FRAME_NAME_LENGTH_OFFSET, name.length, true);
        view.setUint32(used + wire.STACK_FRAME_FILE_LENGTH_OFFSET, file.length, true);
        packet.set(name, used + wire.STACK_FRAME_HEADER_BYTES);
        packet.set(file, used + wire.STACK_FRAME_HEADER_BYTES + name.length);
        used += length;
        count++;
      }
    }
    view.setUint32(0, wire.STACK_MAGIC, true);
    view.setUint16(wire.STACK_VERSION_OFFSET, version === 1 ? wire.STACK_VERSION : wire.STACK2_VERSION, true);
    view.setUint16(wire.STACK_FLAGS_OFFSET, flags, true);
    view.setUint32(wire.STACK_COUNT_OFFSET, count, true);
    view.setUint32(wire.STACK_LENGTH_OFFSET, used, true);
    // Re-read after synchronous formatting: a host callback can grow memory.
    // No view of guest storage is retained, transferred or used across await.
    try {
      writeProcessBytes(memory, offset, packet.subarray(0, used));
    } catch { return wire.STACK_INVALID_ADDRESS; }
    return used;
  };
}
