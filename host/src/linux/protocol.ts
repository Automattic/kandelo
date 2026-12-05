// SPDX-License-Identifier: GPL-2.0-or-later

export const VERSION = 5;
export const LINUX_SERVICE_ADDRESS = "192.0.2.1";
export const LINUX_SERVICE_PORT = 7022;
export const LINUX_HTTP_SERVICE_PORT = 7023;
export const HEADER_BYTES = 6;
export const MAX_FRAME_BYTES = 262144;
export const MAX_FIELD_BYTES = 65535;
export const MAX_DATA_BYTES = 16384;
export const MAX_OPTIONS = 1024;

export const Frame = {
  OPEN: 1, DATA: 2, RESIZE: 3, SIGNAL: 4, EOF: 5,
  STATUS: 6, LIST_DISTROS: 7, SHUTDOWN: 8, OPENED: 9, STDERR: 10,
  EXIT: 11, ERROR: 12, PROGRESS: 13, QUIESCED: 14, TTY_DATA: 15,
  AGENT_STATUS: 16, AGENT_REGISTER: 17, AGENT_REQUEST: 18, AGENT_REPLY: 19,
} as const;
export const Option = { ARG: 1, ENV: 2, CWD: 3, DISTRO: 4, TERM: 5, KANDELO_CWD: 6 } as const;
export const Stdio = { CLOSED: 0, PIPE: 1, TERMINAL: 2 } as const;
type StdioKind = typeof Stdio[keyof typeof Stdio];

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
export const encodeText = (value: string): Uint8Array => encoder.encode(value);

export class LinuxRunError extends Error {
  constructor(readonly errno: number, message: string) { super(message); }
}

function invalid(message: string): never {
  throw new LinuxRunError(71, message); // EPROTO
}

export function decodeText(bytes: Uint8Array): string {
  let value: string;
  try {
    value = decoder.decode(bytes);
  } catch {
    invalid("invalid UTF-8 in request");
  }
  if (value.includes("\0")) invalid("unexpected null byte in request");
  return value;
}

export interface WindowSize { rows: number; cols: number; xpixel: number; ypixel: number }

export function decodeWindowSize(bytes: Uint8Array): WindowSize {
  if (bytes.byteLength !== 8) invalid("invalid terminal size");
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return {
    rows: view.getUint16(0, true) || 24,
    cols: view.getUint16(2, true) || 80,
    xpixel: view.getUint16(4, true),
    ypixel: view.getUint16(6, true),
  };
}

export interface OpenRequest {
  version: number;
  argv: string[];
  env: Record<string, string>;
  cwd?: string;
  kandeloCwd?: string;
  home?: string;
  distro?: string;
  term?: string;
  size: WindowSize;
  stdin: StdioKind;
  stdout: StdioKind;
  stderr: StdioKind;
}

function decodeStdio(kind: number): StdioKind {
  if (kind !== Stdio.CLOSED && kind !== Stdio.PIPE && kind !== Stdio.TERMINAL) {
    invalid("invalid standard file descriptor type");
  }
  return kind;
}

export function decodeOpen(bytes: Uint8Array, version = VERSION): OpenRequest {
  if (bytes.length < 11) invalid("incomplete OPEN");
  const request: OpenRequest = {
    version,
    argv: [],
    env: Object.create(null),
    size: decodeWindowSize(bytes.subarray(0, 8)),
    stdin: decodeStdio(bytes[8]),
    stdout: decodeStdio(bytes[9]),
    stderr: decodeStdio(bytes[10]),
  };
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let count = 0;
  for (let offset = 11; offset < bytes.length;) {
    if (++count > MAX_OPTIONS || offset + 3 > bytes.length) invalid("invalid OPEN options");
    const kind = bytes[offset];
    const start = offset + 3;
    offset = start + view.getUint16(offset + 1, true);
    if (offset > bytes.length) invalid("incomplete OPEN option");
    const value = decodeText(bytes.subarray(start, offset));
    switch (kind) {
      case Option.ARG: request.argv.push(value); break;
      case Option.ENV: {
        const equals = value.indexOf("=");
        const key = value.slice(0, equals);
        if (equals < 0 || !/^[A-Za-z_][A-Za-z0-9_]*$/.test(key)) invalid("invalid environment entry");
        request.env[key] = value.slice(equals + 1);
        break;
      }
      case Option.CWD:
        if (request.cwd !== undefined || !value.startsWith("/")) invalid("invalid Linux working directory");
        request.cwd = value;
        break;
      case Option.KANDELO_CWD:
        if (version < 3 || request.kandeloCwd !== undefined || !value.startsWith("/")) invalid("invalid Kandelo working directory");
        request.kandeloCwd = value;
        break;
      case Option.DISTRO:
        if (request.distro !== undefined || !/^[a-z0-9][a-z0-9-]{0,31}$/.test(value)) invalid("invalid distro name");
        request.distro = value;
        break;
      case Option.TERM:
        if (request.term !== undefined || !/^[ -~]{1,64}$/.test(value)) invalid("invalid terminal name");
        request.term = value;
        break;
      default: invalid("unknown OPEN option");
    }
  }
  if (!request.argv[0]) invalid("no Linux program specified");
  return request;
}

export function encodeFrame(type: number, payload: Uint8Array = new Uint8Array()): Uint8Array {
  if (payload.length > MAX_FRAME_BYTES) invalid("outgoing frame exceeds size limit");
  const bytes = new Uint8Array(HEADER_BYTES + payload.length);
  bytes[0] = type;
  new DataView(bytes.buffer).setUint32(2, payload.length, true);
  bytes.set(payload, HEADER_BYTES);
  return bytes;
}

export function encodeError(error: LinuxRunError): Uint8Array {
  const message = encodeText(error.message).subarray(0, MAX_DATA_BYTES - 4);
  const bytes = new Uint8Array(4 + message.length);
  new DataView(bytes.buffer).setUint32(0, error.errno, true);
  bytes.set(message, 4);
  return bytes;
}

export class ProtocolReader {
  private buffered: Uint8Array = new Uint8Array(0);
  constructor(private readonly reader: ReadableStreamDefaultReader<Uint8Array>) {}

  private async bytes(length: number, allowEof = false): Promise<Uint8Array | null> {
    const result = new Uint8Array(length);
    let offset = 0;
    while (offset < length) {
      if (this.buffered.length === 0) {
        const next = await this.reader.read();
        if (next.done) {
          if (allowEof && offset === 0) return null;
          invalid("incomplete linux-run request");
        }
        this.buffered = next.value;
      }
      const size = Math.min(length - offset, this.buffered.length);
      result.set(this.buffered.subarray(0, size), offset);
      this.buffered = this.buffered.subarray(size);
      offset += size;
    }
    return result;
  }

  async hello(): Promise<number | null> {
    const line: number[] = [];
    while (line.length < 32) {
      const byte = await this.bytes(1, line.length === 0);
      if (!byte) return null;
      if (byte[0] === 10) {
        const match = /^linux-run\/([1-9][0-9]{0,8})$/.exec(decodeText(Uint8Array.from(line)));
        if (!match) invalid("no shared linux-run protocol version");
        return Math.min(Number(match[1]), VERSION);
      }
      line.push(byte[0]);
    }
    invalid("invalid linux-run protocol hello");
  }

  async frame(): Promise<{ type: number; payload: Uint8Array } | null> {
    const header = await this.bytes(HEADER_BYTES, true);
    if (!header) return null;
    const length = new DataView(header.buffer).getUint32(2, true);
    const type = header[0];
    const limit = type === Frame.OPEN ? MAX_FRAME_BYTES : MAX_DATA_BYTES;
    if (header[1] !== 0 || length > limit) invalid("invalid frame header");
    return { type, payload: (await this.bytes(length))! };
  }
}
