/**
 * Requests of whoever owns a computer: the page that shows it, or the program
 * that embeds it. Rust reads them and writes the answers
 * (`wasm_posix_shared::computer_request_wire`). The kernel Worker between the
 * two passes both on unread.
 */
import { ERRNO, COMPUTER_REQUEST_WIRE as WIRE, STRUCT_SIZE_WASM_STAT } from "../generated/abi";
import type { VfsChangeEvent } from "../vfs/types";
import type { VfsDirEntrySnapshot, VfsPathStat } from "../vfs/vfs";

/** To the kernel Worker: `record` is for the kernel. */
export interface ComputerRequestMessage {
  type: "computer_request";
  requestId: number;
  record: Uint8Array;
}

/** To the kernel Worker: the answer to `requestId` is not wanted any more. */
export interface ComputerRequestEndMessage {
  type: "computer_request_end";
  requestId: number;
}

/** From the kernel Worker: the next pieces of an answer. */
export interface ComputerAnswerMessage {
  type: "computer_answer";
  requestId: number;
  pieces: Uint8Array<ArrayBuffer>[];
  /** With the last ones: 0, or the errno with which the request failed. */
  end?: number;
}

/** Gets the pieces of an answer. `end` comes with the last, as in `ComputerAnswerMessage`. */
export type ComputerAnswerListener = (pieces: Uint8Array<ArrayBuffer>[], end?: number) => void;

/** The buffers worth handing over. To copy a small one takes less time. */
export function buffersToTransfer(pieces: readonly Uint8Array<ArrayBuffer>[]): ArrayBuffer[] {
  return pieces.filter((piece) => piece.byteLength > 16_384).map((piece) => piece.buffer);
}

export class ComputerRequestError extends Error {
  constructor(message: string, readonly errno: number) {
    super(message);
    this.name = "ComputerRequestError";
  }
}

export const COMPUTER_REQUEST = WIRE.kinds;

/** Two numbers of 32 bits as one value of a request. */
export function halves(lower: number, upper: number): bigint {
  return BigInt(upper) << 32n | BigInt(lower);
}

/** `body` is what a request to write has behind the name. */
export function encodeComputerRequest(
  kind: number, name: string, values: readonly (number | bigint)[] = [], body?: Uint8Array,
): Uint8Array<ArrayBuffer> {
  const encoded = new TextEncoder().encode(name);
  const start = WIRE.headerBytes + encoded.byteLength;
  const record = new Uint8Array(start + (body?.byteLength ?? 0));
  const view = new DataView(record.buffer);
  view.setUint32(WIRE.kind, kind, true);
  view.setUint32(WIRE.nameLength, encoded.byteLength, true);
  values.forEach((value, index) => view.setBigUint64(WIRE.values + 8 * index, BigInt(value), true));
  record.set(encoded, WIRE.headerBytes);
  if (body !== undefined) record.set(body, start);
  return record;
}

/** The bytes of an answer from `start` on. */
export function joinPieces(pieces: readonly Uint8Array[], start = 0): Uint8Array<ArrayBuffer> {
  const length = pieces.reduce((sum, piece) => sum + piece.byteLength, 0) - start;
  if (length < 0) throw new ComputerRequestError("The kernel's answer is too short", ERRNO.EIO);
  const bytes = new Uint8Array(length);
  let at = -start;
  for (const piece of pieces) {
    if (at + piece.byteLength > 0) bytes.set(at < 0 ? piece.subarray(-at) : piece, Math.max(0, at));
    at += piece.byteLength;
  }
  return bytes;
}

/** Writes numbers and texts as Rust reads them. */
export class RecordWriter {
  #bytes = new Uint8Array(256);
  #length = 0;

  /** Make room for `count` more bytes, and say where they are. */
  #add(count: number): number {
    const at = this.#length;
    this.#length += count;
    if (this.#length > this.#bytes.byteLength) {
      const larger = new Uint8Array(Math.max(this.#length, 2 * this.#bytes.byteLength));
      larger.set(this.#bytes);
      this.#bytes = larger;
    }
    return at;
  }

  byte(value: number): void { this.#bytes[this.#add(1)] = value; }

  /** A number of 32 bits. */
  word(value: number): void {
    const at = this.#add(4);
    new DataView(this.#bytes.buffer).setUint32(at, value, true);
  }

  /** A number of 64 bits. */
  number(value: number | bigint): void {
    const at = this.#add(8);
    new DataView(this.#bytes.buffer).setBigInt64(at, BigInt(value), true);
  }

  /** `bytes` behind their length. */
  blob(bytes: Uint8Array): void {
    this.word(bytes.byteLength);
    const at = this.#add(bytes.byteLength);
    this.#bytes.set(bytes, at);
  }

  text(value: string): void { this.blob(new TextEncoder().encode(value)); }

  finish(): Uint8Array<ArrayBuffer> { return this.#bytes.slice(0, this.#length); }
}

export class AnswerReader {
  #at = 0;
  readonly #bytes: Uint8Array;
  readonly #view: DataView;

  constructor(bytes: Uint8Array) {
    this.#bytes = bytes;
    this.#view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  }

  get done(): boolean { return this.#at === this.#bytes.byteLength; }

  /** Go on past the next `length` bytes, and say where they are. */
  #take(length: number): number {
    if (length > this.#bytes.byteLength - this.#at) {
      throw new ComputerRequestError("The kernel's answer is too short", ERRNO.EIO);
    }
    this.#at += length;
    return this.#at - length;
  }

  byte(): number { return this.#bytes[this.#take(1)]!; }

  text(): string {
    const length = this.word();
    const start = this.#take(length);
    return new TextDecoder().decode(this.#bytes.subarray(start, start + length));
  }

  /** A number of 32 bits. */
  word(): number { return this.#view.getUint32(this.#take(4), true); }

  /** A signed number of 64 bits, as a `bigint` only if it has to be. */
  signed(): number | bigint {
    const value = this.#view.getBigInt64(this.#take(8), true);
    return Number.isSafeInteger(Number(value)) ? Number(value) : value;
  }

  number(): number {
    return this.#safe(this.#view.getBigUint64(this.#take(8), true));
  }

  #safe(value: bigint): number {
    if (value > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new ComputerRequestError("A size in the kernel's answer is too large", ERRNO.EOVERFLOW);
    }
    return Number(value);
  }

  description(): VfsPathStat {
    const at = this.#take(STRUCT_SIZE_WASM_STAT);
    const { st_mode, st_uid, st_gid, st_size } = WIRE.description;
    return {
      mode: this.#view.getUint32(at + st_mode, true),
      uid: this.#view.getUint32(at + st_uid, true),
      gid: this.#view.getUint32(at + st_gid, true),
      size: this.#safe(this.#view.getBigUint64(at + st_size, true)),
    };
  }
}

export function readDescription(pieces: readonly Uint8Array[]): VfsPathStat {
  return new AnswerReader(joinPieces(pieces)).description();
}

export function readListing(pieces: readonly Uint8Array[]): VfsDirEntrySnapshot[] {
  const reader = new AnswerReader(joinPieces(pieces));
  const entries: VfsDirEntrySnapshot[] = [];
  while (!reader.done) {
    const name = reader.text();
    const description = reader.description();
    const target = reader.text();
    const changed = reader.word() === 1;
    entries.push({ name, ...description, ...(target === "" ? {} : { target }), changed });
  }
  return entries;
}

/** The changes in a part of an answer that goes on. */
export function readChanges(pieces: readonly Uint8Array[]): VfsChangeEvent[] {
  const reader = new AnswerReader(joinPieces(pieces));
  const changes: VfsChangeEvent[] = [];
  while (!reader.done) {
    changes.push({ kind: reader.byte() === WIRE.removed ? "delete" : "modify", path: reader.text(), t: Date.now() });
  }
  return changes;
}

export function readFileAnswer(pieces: readonly Uint8Array[]): VfsPathStat & { data: Uint8Array<ArrayBuffer> } {
  // The first piece has all of the description.
  const description = new AnswerReader(pieces[0] ?? new Uint8Array(0)).description();
  return { ...description, data: joinPieces(pieces, STRUCT_SIZE_WASM_STAT) };
}

/** Whether the request failed because no such file is there. */
export function isAbsent(error: unknown): error is ComputerRequestError {
  return error instanceof ComputerRequestError && (error.errno === ERRNO.ENOENT || error.errno === ERRNO.ENOTDIR);
}

/** Whether the request failed because there is no such process. */
export function isGone(error: unknown): error is ComputerRequestError {
  return error instanceof ComputerRequestError && error.errno === ERRNO.ESRCH;
}

/** An answer that is a list of texts. */
export function readTexts(pieces: readonly Uint8Array[]): string[] {
  const reader = new AnswerReader(joinPieces(pieces));
  const texts: string[] = [];
  while (!reader.done) texts.push(reader.text());
  return texts;
}
