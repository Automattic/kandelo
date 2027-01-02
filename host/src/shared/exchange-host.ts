/**
 * Kandelo exchange, host side: what the page writes and reads of the kernel's
 * records (`wasm_posix_shared::computer_request_wire::exchange`), and the cache
 * that serves the bytes of offered files to the kernel.
 *
 * The kernel reads an input's bytes on demand through
 * `host_exchange_source_read`, which must answer synchronously. A cache miss
 * answers `-EAGAIN` and asks the side that offered the source (the main
 * thread on both hosts) for the range; when the bytes arrive the worker
 * caches them and wakes the blocked syscall, which reads again and hits.
 *
 * WHY the cache is not in the kernel: it holds up to 1 MiB for each file that
 * is read, and the kernel's memory never shrinks.
 */
import { ERRNO, COMPUTER_REQUEST_WIRE } from "../generated/abi";
import { AnswerReader, joinPieces, RecordWriter } from "./request-record";

const WIRE = COMPUTER_REQUEST_WIRE.exchange;
const { EAGAIN, EIO } = ERRNO;

export type ExchangeActivation = "on-demand" | "off";

/** What the kernel reports about the consumer (spec: ExchangeConsumerState). */
export interface ExchangeConsumerState {
  state: "unavailable" | "idle" | "starting" | "ready";
  activation: ExchangeActivation;
  lastFailure?: { exitStatus?: number; signal?: number; errno?: number };
}

/** One entry of an offer. */
export interface ExchangeOfferEntry {
  kind: keyof typeof WIRE.entries;
  /** The page's own number for its bytes; 0 for a directory. */
  source: bigint;
  /** 0 unless it is a file. */
  size: number;
  /** Outermost directory first. */
  path: readonly string[];
  mtimeMs: number;
  index: number;
  mimeType?: string;
  originUrl?: string;
}

/** The entries as the body of an offer. Throws a `RangeError` for a number that does not fit. */
export function encodeOffer(entries: readonly ExchangeOfferEntry[]): Uint8Array<ArrayBuffer> {
  const body = new RecordWriter();
  for (const entry of entries) {
    const record = new RecordWriter();
    record.byte(WIRE.entries[entry.kind]);
    record.number(entry.source);
    record.number(entry.size);
    record.number(Math.floor(entry.mtimeMs));
    record.word(entry.index);
    record.word(entry.path.length);
    for (const part of entry.path) record.text(part);
    record.text(entry.mimeType ?? "");
    record.text(entry.originUrl ?? "");
    record.text("");
    body.blob(record.finish());
  }
  return body.finish();
}

export interface ExchangeOffered {
  /** Programs see it already. */
  committed: boolean;
  batch: string;
  entries: string[];
}

export function readOffered(pieces: readonly Uint8Array[]): ExchangeOffered {
  const reader = new AnswerReader(joinPieces(pieces));
  const committed = reader.byte() === 1;
  const batch = reader.text();
  const entries: string[] = [];
  while (!reader.done) entries.push(reader.text());
  return { committed, batch, entries };
}

export type ExchangeSettleOutcome = keyof typeof WIRE.settled;

/** What the kernel reports. Batches and outputs have their numbers as text. */
export type ExchangeEvent =
  | { kind: "committed"; batch: string }
  | { kind: "settled"; batch: string; outcome: ExchangeSettleOutcome; status: string }
  | { kind: "status"; batch: string; status: string }
  | { kind: "source-released"; source: bigint }
  | {
    kind: "output-published";
    output: string;
    /** A FIFO the host reads once; its `size` is 0. */
    stream: boolean;
    size: number;
    name: string;
    mimeType: string;
    derivedFrom: string[];
  }
  | { kind: "output-withdrawn"; output: string }
  | { kind: "consumer"; consumer: ExchangeConsumerState };

function nameOf<Name extends string>(names: Readonly<Record<Name, number>>, value: number): Name {
  const name = (Object.keys(names) as Name[]).find((candidate) => names[candidate] === value);
  if (name === undefined) throw new RangeError(`unknown value in an exchange record: ${value}`);
  return name;
}

function readConsumerRecord(reader: AnswerReader): ExchangeConsumerState {
  const state = nameOf(WIRE.consumers, reader.byte());
  const activation = reader.byte() === 1 ? "on-demand" : "off";
  const failure = reader.byte();
  const value = reader.word() | 0;
  if (failure === 0) return { state, activation };
  const name = nameOf(WIRE.failures, failure);
  return { state, activation, lastFailure: name === "exit" ? { exitStatus: value } : { [name]: value } };
}

export function readConsumer(pieces: readonly Uint8Array[]): ExchangeConsumerState {
  return readConsumerRecord(new AnswerReader(joinPieces(pieces)));
}

/** The events in a part of an answer that goes on. */
export function readExchangeEvents(pieces: readonly Uint8Array[]): ExchangeEvent[] {
  const reader = new AnswerReader(joinPieces(pieces));
  const events: ExchangeEvent[] = [];
  while (!reader.done) {
    const kind = nameOf(WIRE.events, reader.byte());
    switch (kind) {
      case "committed":
        events.push({ kind, batch: reader.text() });
        break;
      case "settled":
        events.push({
          kind, batch: reader.text(), outcome: nameOf(WIRE.settled, reader.byte()), status: reader.text(),
        });
        break;
      case "status":
        events.push({ kind, batch: reader.text(), status: reader.text() });
        break;
      case "sourceReleased":
        events.push({ kind: "source-released", source: BigInt(reader.number()) });
        break;
      case "outputPublished": {
        const output = reader.text();
        const stream = reader.byte() === 1;
        const size = reader.number();
        const name = reader.text();
        const mimeType = reader.text();
        const derivedFrom = Array.from({ length: reader.word() }, () => reader.text());
        events.push({ kind: "output-published", output, stream, size, name, mimeType, derivedFrom });
        break;
      }
      case "outputWithdrawn":
        events.push({ kind: "output-withdrawn", output: reader.text() });
        break;
      case "consumer":
        events.push({ kind, consumer: readConsumerRecord(reader) });
        break;
    }
  }
  return events;
}

/** Asks the side that offered `source` for `length` bytes at `offset`. */
export type ExchangeRangeRequester = (source: bigint, offset: bigint, length: number) => void;

interface CachedRange {
  offset: bigint;
  bytes: Uint8Array;
  /** How many bytes were asked for; fewer means the source ran out. */
  requested: number;
}

/**
 * Serves `host_exchange_source_read` from fetched ranges. Reads are clamped
 * by the kernel to the file's size, so a short answer from the source is end
 * of data. Each source keeps one window; a miss asks for a whole window, so
 * sequential reads fetch once per window, not once per syscall.
 */
export class ExchangeSourceCache {
  readonly #windows = new Map<bigint, CachedRange>();
  readonly #inFlight = new Map<bigint, bigint>();
  readonly #failed = new Map<bigint, number>();
  readonly #answered: () => void;
  readonly #windowBytes: number;
  /** Whoever offered the files, and so has their bytes. */
  requestRange: ExchangeRangeRequester = () => {};

  /** `answered`: what a read waits for may be here. */
  constructor(answered: () => void, windowBytes = 1 << 20) {
    this.#answered = answered;
    this.#windowBytes = windowBytes;
  }

  /**
   * The kernel import: bytes, `-EAGAIN` while fetching, or `-errno`. The
   * kernel never reads past a file's declared size, so a read beyond a short
   * window means the source is shorter than it claimed: EIO, not end of file.
   */
  read(source: bigint, offset: bigint, dest: Uint8Array): number {
    const failure = this.#failed.get(source);
    if (failure !== undefined) return -failure;
    const window = this.#windows.get(source);
    if (window !== undefined && offset >= window.offset) {
      const start = Number(offset - window.offset);
      if (start < window.bytes.byteLength) {
        const count = Math.min(window.bytes.byteLength - start, dest.byteLength);
        dest.set(window.bytes.subarray(start, start + count));
        return count;
      }
      if (start < window.requested) return -EIO;
    }
    if (this.#inFlight.get(source) !== offset) {
      this.#inFlight.set(source, offset);
      this.requestRange(source, offset, Math.max(this.#windowBytes, dest.byteLength));
    }
    return -EAGAIN;
  }

  /** The source answered a request for `requested` bytes at `offset`. */
  fulfill(source: bigint, offset: bigint, requested: number, bytes: Uint8Array): void {
    if (this.#inFlight.get(source) === offset) this.#inFlight.delete(source);
    this.#windows.set(source, { offset, bytes, requested });
    this.#answered();
  }

  /** The source could not answer: later reads fail with `errno` (EIO if unset). */
  fail(source: bigint, errno: number = EIO): void {
    this.#inFlight.delete(source);
    this.#windows.delete(source);
    this.#failed.set(source, errno);
    this.#answered();
  }

  /** The kernel no longer references the source. */
  release(source: bigint): void {
    this.#inFlight.delete(source);
    this.#windows.delete(source);
    this.#failed.delete(source);
  }
}

/** Main → kernel worker: the bytes (or failure) for a range request. */
export interface ExchangeRangeMessage {
  type: "exchange_range";
  source: bigint;
  offset: bigint;
  requested: number;
  bytes?: Uint8Array;
  errno?: number;
  /** Instead of an answer: the kernel reads this source no more. */
  released?: true;
}

/** Kernel worker → main: read `length` bytes of `source` at `offset`. */
export interface ExchangeRangeRequestMessage {
  type: "exchange_range_request";
  source: bigint;
  offset: bigint;
  length: number;
}
