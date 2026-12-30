/**
 * Frames between the CI image's guest shim (`crates/kandelo-guest-shim`) and
 * its guest daemon (`owner/node/guest-exec-daemon.ts`). Keep in step with
 * `crates/kandelo-guest-shim/src/protocol.rs`, which documents the format.
 *
 * Every frame is a little-endian u32 length of what follows, a one-byte kind
 * and the payload.
 */

export const GUEST_EXEC_PROTOCOL_VERSION = 1;
export const GUEST_EXEC_MAX_FRAME = 16 << 20;

export const FrameKind = {
  START: 1,
  STDIN: 2,
  STDIN_EOF: 3,
  SIGNAL: 4,
  RESIZE: 5,
  STARTED: 16,
  STDOUT: 17,
  STDERR: 18,
  EXIT: 19,
  ERROR: 20,
} as const;

export interface GuestExecFrame {
  kind: number;
  payload: Uint8Array;
}

/** What a shim asks to run. Strings arrive as bytes. */
export interface GuestExecStart {
  path: Uint8Array;
  argv: Uint8Array[];
  env: Uint8Array[];
  cwd: Uint8Array;
  /** `{ rows, cols }` when the shim's standard input is a terminal. */
  tty: { rows: number; cols: number } | null;
}

export function encodeFrame(kind: number, payload: Uint8Array = new Uint8Array()): Uint8Array {
  if (payload.byteLength + 1 > GUEST_EXEC_MAX_FRAME) throw new RangeError("frame too large");
  const frame = new Uint8Array(5 + payload.byteLength);
  const view = new DataView(frame.buffer);
  view.setUint32(0, payload.byteLength + 1, true);
  frame[4] = kind;
  frame.set(payload, 5);
  return frame;
}

/** Splits a byte stream into frames as it arrives. */
export class FrameReader {
  private buffered = new Uint8Array();

  /** The complete frames `chunk` finishes; throws on a malformed length. */
  push(chunk: Uint8Array): GuestExecFrame[] {
    const joined = new Uint8Array(this.buffered.byteLength + chunk.byteLength);
    joined.set(this.buffered);
    joined.set(chunk, this.buffered.byteLength);
    const frames: GuestExecFrame[] = [];
    let offset = 0;
    while (joined.byteLength - offset >= 4) {
      const length = new DataView(joined.buffer, offset, 4).getUint32(0, true);
      if (length === 0 || length > GUEST_EXEC_MAX_FRAME) throw new Error(`bad frame length ${length}`);
      if (joined.byteLength - offset - 4 < length) break;
      frames.push({
        kind: joined[offset + 4]!,
        payload: joined.slice(offset + 5, offset + 4 + length),
      });
      offset += 4 + length;
    }
    this.buffered = joined.slice(offset);
    return frames;
  }
}

class Cursor {
  private offset = 0;
  constructor(private readonly data: Uint8Array) {}
  private take(n: number): Uint8Array {
    if (this.offset + n > this.data.byteLength) throw new Error("truncated payload");
    const out = this.data.subarray(this.offset, this.offset + n);
    this.offset += n;
    return out;
  }
  u8(): number { return this.take(1)[0]!; }
  u16(): number { const b = this.take(2); return b[0]! | (b[1]! << 8); }
  u32(): number { const b = this.take(4); return new DataView(b.buffer, b.byteOffset, 4).getUint32(0, true); }
  bytes(): Uint8Array { return this.take(this.u32()).slice(); }
  list(): Uint8Array[] {
    const count = this.u32();
    const out: Uint8Array[] = [];
    for (let i = 0; i < count; i++) out.push(this.bytes());
    return out;
  }
}

export function decodeStart(payload: Uint8Array): GuestExecStart {
  const cursor = new Cursor(payload);
  const version = cursor.u32();
  if (version !== GUEST_EXEC_PROTOCOL_VERSION) {
    throw new Error(`guest shim protocol version ${version}, daemon speaks ${GUEST_EXEC_PROTOCOL_VERSION}`);
  }
  const path = cursor.bytes();
  const argv = cursor.list();
  const env = cursor.list();
  const cwd = cursor.bytes();
  const tty = cursor.u8() !== 0;
  const rows = cursor.u16();
  const cols = cursor.u16();
  return { path, argv, env, cwd, tty: tty ? { rows, cols } : null };
}

export function encodeStart(start: GuestExecStart): Uint8Array {
  const parts: Uint8Array[] = [];
  const u32 = (value: number) => {
    const b = new Uint8Array(4);
    new DataView(b.buffer).setUint32(0, value, true);
    parts.push(b);
  };
  const bytes = (value: Uint8Array) => { u32(value.byteLength); parts.push(value); };
  const list = (values: Uint8Array[]) => { u32(values.length); values.forEach(bytes); };
  u32(GUEST_EXEC_PROTOCOL_VERSION);
  bytes(start.path);
  list(start.argv);
  list(start.env);
  bytes(start.cwd);
  const tail = new Uint8Array(5);
  tail[0] = start.tty ? 1 : 0;
  const view = new DataView(tail.buffer);
  view.setUint16(1, start.tty?.rows ?? 0, true);
  view.setUint16(3, start.tty?.cols ?? 0, true);
  parts.push(tail);
  const out = new Uint8Array(parts.reduce((n, p) => n + p.byteLength, 0));
  let offset = 0;
  for (const part of parts) { out.set(part, offset); offset += part.byteLength; }
  return out;
}

export function decodeSignal(payload: Uint8Array): number {
  return new Cursor(payload).u32();
}

export function encodeSignal(signal: number): Uint8Array {
  const out = new Uint8Array(4);
  new DataView(out.buffer).setUint32(0, signal, true);
  return out;
}

export function decodeResize(payload: Uint8Array): { rows: number; cols: number } {
  const cursor = new Cursor(payload);
  return { rows: cursor.u16(), cols: cursor.u16() };
}

export function encodeResize(rows: number, cols: number): Uint8Array {
  const out = new Uint8Array(4);
  const view = new DataView(out.buffer);
  view.setUint16(0, rows, true);
  view.setUint16(2, cols, true);
  return out;
}

/** `i32 status, u32 signal` (0 when the program did not die of a signal). */
export function encodeExit(status: number, signal: number): Uint8Array {
  const out = new Uint8Array(8);
  const view = new DataView(out.buffer);
  view.setInt32(0, status, true);
  view.setUint32(4, signal, true);
  return out;
}

export function decodeExit(payload: Uint8Array): { status: number; signal: number } {
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  return { status: view.getInt32(0, true), signal: view.getUint32(4, true) };
}

export function encodePid(pid: number): Uint8Array {
  return encodeSignal(pid);
}
