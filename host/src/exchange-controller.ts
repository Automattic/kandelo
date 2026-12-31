/**
 * Kandelo exchange on the main thread: the host interface, shared by the
 * Node.js and browser hosts so both behave the same.
 *
 * The kernel owns exchange state and is asked with records
 * (machine-request.ts); this side owns what the kernel cannot: the sources
 * behind inputs (Blobs, streams) and the leases on outputs.
 *
 * - `offer()` stages a batch. It resolves once the batch is visible to the
 *   guest, or rejects with a typed reason. A batch waiting for a consumer
 *   resolves when one arrives, or fails with `consumer-timeout`.
 *   A `Blob` becomes a regular file whose bytes are read on demand; a
 *   `ReadableStream` becomes a FIFO the host writes as readers make room.
 * - `onOutput()` registers the single output listener. Each output's lease
 *   lasts until the listener's returned promise settles and every stream
 *   from `read()` has closed; then the output is released from `outbox/`.
 *   A listener that ignores an output releases it at once, so ignoring
 *   leaks nothing. Aborting the listener's signal ends every lease. A
 *   streamed output is read once, and its stream closes only if the guest
 *   declared it `complete`.
 *
 * Nothing here turns an output into a file, a download, or anything else:
 * that is the embedding app's decision.
 */

import {
  encodeOffer,
  type ExchangeConsumerState,
  type ExchangeEvent,
  type ExchangeOffered,
  type ExchangeOfferEntry,
  type ExchangeRangeMessage,
  readConsumer,
  readExchangeEvents,
  readOffered,
} from "./exchange-host";
import { ERRNO, MACHINE_REQUEST_WIRE } from "./generated/abi";
import { joinPieces, MACHINE_REQUEST, MachineRequestError } from "./machine-request";

/** One file or directory the host offers. */
export interface ExchangeItem {
  name: string;
  /** Directories inside the batch, outermost first (folder drops). */
  dirs?: readonly string[];
  /** The bytes: a Blob (a file) or a stream (a FIFO); omit for an empty directory. */
  source?: Blob | ReadableStream<Uint8Array>;
  mimeType?: string;
  modifiedMs?: number;
  originUrl?: string;
}

export type ExchangeSource = "drop" | "picker" | "paste" | "share" | "api";
export type { ExchangeConsumerState };

export type ExchangeOfferFailure =
  /** No executable at the agent path and no consumer: nothing could take it. */
  | "unavailable"
  | "consumer-timeout"
  | "quota"
  | "invalid-name"
  | "aborted"
  | "failed";

export class ExchangeOfferError extends Error {
  constructor(readonly reason: ExchangeOfferFailure, message: string) {
    super(message);
    this.name = "ExchangeOfferError";
  }
}

export interface ExchangeSettlement {
  outcome: "removed" | "discarded" | "cancelled";
  status?: string;
}

export interface ExchangeBatch {
  readonly id: string;
  readonly entries: readonly { id: string; path: string }[];
  readonly status: string | undefined;
  onStatus(listener: (status: string) => void): () => void;
  /** Resolves when the batch leaves the inbox. */
  readonly settled: Promise<ExchangeSettlement>;
  /** Resolves when the kernel references none of the batch's sources. */
  readonly released: Promise<void>;
  cancel(): void;
}

export interface ExchangeOutput {
  readonly id: string;
  readonly name: string;
  readonly kind: "stored" | "stream";
  /** Stored outputs only. */
  readonly size?: number;
  readonly mimeType?: string;
  readonly derivedFrom: readonly string[];
  /**
   * Stored: bytes from `range.start` (default 0) to `range.end` (default the
   * end), any number of times. Stream: the bytes as the guest writes them,
   * once; the stream errors unless the guest declared it `complete`.
   */
  read(range?: { start?: number; end?: number }): ReadableStream<Uint8Array>;
  /** Resolves when the guest withdraws the output. */
  readonly withdrawn: Promise<void>;
}

export type ExchangeOutputListener = (
  output: ExchangeOutput,
  scope: { signal: AbortSignal },
) => void | Promise<void>;

export interface ExchangeStats {
  sources: number;
  batches: number;
  leases: number;
  listener: boolean;
}

/** How the controller talks to the kernel. */
export interface ExchangeTransport {
  /** Rejects with a `MachineRequestError` if the kernel refuses. */
  ask(kind: number, name: string, values?: readonly number[], body?: Uint8Array): Promise<Uint8Array[]>;
  /** Gives `listener` each part of an answer that goes on, until the function it returns is called. */
  follow(kind: number, listener: (pieces: Uint8Array[]) => void): () => void;
  sendRange(message: ExchangeRangeMessage, transfer: Transferable[]): void;
}

const READ_CHUNK_BYTES = 64 * 1024;
const { goesOn: GOES_ON, ends: ENDS, fails: FAILS } = MACHINE_REQUEST_WIRE.exchange;

/**
 * The exchange quota for `work/` and `outbox/`: the smaller of 256 MiB and a
 * quarter of the kernel's memory, since those bytes live in kernel memory.
 */
export function exchangeByteLimit(kernelMaxPages: number): number {
  return Math.min(256 * 1024 * 1024, Math.floor((kernelMaxPages * 65536) / 4));
}
const DEFAULT_CONSUMER_TIMEOUT_MS = 30_000;

/**
 * A batch is tracked until it has both settled and released every source:
 * the kernel reports a settlement before the source releases it causes.
 */
interface BatchState {
  settle: (settlement: ExchangeSettlement) => void;
  settled: boolean;
  commit?: () => void;
  /** Ends a pending offer's wait when the batch settles before it commits. */
  fail?: (error: ExchangeOfferError) => void;
  status: string | undefined;
  statusListeners: Set<(status: string) => void>;
  sources: Set<bigint>;
  releaseResolvers: Array<() => void>;
}

interface Lease {
  abort: AbortController;
  openStreams: number;
  scopeSettled: boolean;
  released: boolean;
  withdraw: () => void;
}

export class ExchangeController {
  readonly #transport: ExchangeTransport;
  readonly #sources = new Map<bigint, Blob>();
  readonly #streams = new Map<bigint, ReadableStreamDefaultReader<Uint8Array>>();
  /** Reasons to hear of events: the listener, offers, and whoever follows the consumer. */
  #interest = 0;
  #stopFollowing: (() => void) | null = null;
  #nextSource = 1n;
  readonly #batches = new Map<string, BatchState>();
  readonly #leases = new Map<string, Lease>();
  #consumer: ExchangeConsumerState | null = null;
  readonly #consumerListeners = new Set<(state: ExchangeConsumerState) => void>();
  #listener: { callback: ExchangeOutputListener; signal: AbortSignal } | null = null;

  constructor(transport: ExchangeTransport) {
    this.#transport = transport;
  }

  /** Whether a consumer holds `events` now. */
  async consumerPresent(): Promise<boolean> {
    return (await this.consumerState()).state === "ready";
  }

  /**
   * The last consumer state the kernel reported, or null before the first
   * report. Reports arrive while an offer, a lease, or an `onConsumer`
   * listener is live; `consumerState()` asks the kernel now.
   */
  get consumer(): ExchangeConsumerState | null {
    return this.#consumer;
  }

  /** Ask the kernel for its consumer state now. */
  async consumerState(): Promise<ExchangeConsumerState> {
    const state = readConsumer(await this.#transport.ask(MACHINE_REQUEST.consumer, ""));
    this.#setConsumer(state);
    return state;
  }

  /** Follow the consumer state; returns the unsubscribe function. */
  onConsumer(listener: (state: ExchangeConsumerState) => void): () => void {
    this.#consumerListeners.add(listener);
    if (this.#consumerListeners.size === 1) this.#beginInterest();
    this.consumerState().catch(() => {});
    return () => {
      if (this.#consumerListeners.delete(listener) && this.#consumerListeners.size === 0) this.#endInterest();
    };
  }

  #beginInterest(): void {
    if (this.#interest++ > 0) return;
    try {
      this.#stopFollowing = this.#transport.follow(
        MACHINE_REQUEST.watchExchange, (pieces) => { this.handleEvents(readExchangeEvents(pieces)); });
    } catch { /* The kernel is gone: nothing happens any more. */ }
  }

  #endInterest(): void {
    if (--this.#interest > 0) return;
    try { this.#stopFollowing?.(); } catch { /* The kernel is gone. */ }
    this.#stopFollowing = null;
  }

  #setConsumer(state: ExchangeConsumerState): void {
    const before = this.#consumer;
    this.#consumer = state;
    if (JSON.stringify(before) === JSON.stringify(state)) return;
    for (const listener of this.#consumerListeners) listener(state);
  }

  /** Offer files to the guest as one batch. */
  async offer(
    items: readonly ExchangeItem[],
    options: { source?: ExchangeSource; signal?: AbortSignal; consumerTimeoutMs?: number } = {},
  ): Promise<ExchangeBatch> {
    if (options.signal?.aborted) throw new ExchangeOfferError("aborted", "offer aborted");
    const sources = new Set<bigint>();
    const entries: ExchangeOfferEntry[] = items.map((item, index) => {
      const path = [...(item.dirs ?? []), item.name];
      const base = {
        path,
        mtimeMs: item.modifiedMs ?? Date.now(),
        index,
        ...(item.mimeType ? { mimeType: item.mimeType } : {}),
        ...(item.originUrl ? { originUrl: item.originUrl } : {}),
      };
      if (item.source === undefined) {
        return { kind: "directory", source: 0n, size: 0, ...base };
      }
      const source = this.#nextSource++;
      sources.add(source);
      if (item.source instanceof ReadableStream) {
        this.#streams.set(source, item.source.getReader());
        return { kind: "stream", source, size: 0, ...base };
      }
      this.#sources.set(source, item.source);
      return { kind: "file", source, size: item.source.size, ...base };
    });
    this.#beginInterest();
    let offered: ExchangeOffered;
    try {
      const body = encodeOffer(entries);
      offered = readOffered(await this.#transport.ask(
        MACHINE_REQUEST.offerFiles, options.source ?? "api", [0, body.byteLength], body));
    } catch (error) {
      this.#dropSources(sources);
      this.#endInterest();
      if (error instanceof MachineRequestError) throw offerFailure(error.errno);
      if (error instanceof RangeError) throw offerFailure(ERRNO.EINVAL);
      throw error;
    }
    const id = offered.batch;
    let settle!: (settlement: ExchangeSettlement) => void;
    const settled = new Promise<ExchangeSettlement>((resolve) => (settle = resolve));
    const state: BatchState = {
      settle,
      settled: false,
      status: undefined,
      statusListeners: new Set(),
      sources,
      releaseResolvers: [],
    };
    const released = new Promise<void>((resolve) => state.releaseResolvers.push(resolve));
    if (sources.size === 0) state.releaseResolvers.splice(0).forEach((resolve) => resolve());
    this.#batches.set(id, state);
    // The offer's interest lasts until the batch has settled and released
    // every source (see #forgetIfDone), so the host keeps learning of
    // releases and stream demand after the settlement.
    const batch: ExchangeBatch = {
      id,
      entries: offered.entries.map((entryId, index) => ({ id: entryId, path: entries[index]!.path.join("/") })),
      get status() {
        return state.status;
      },
      onStatus: (listener) => {
        state.statusListeners.add(listener);
        return () => state.statusListeners.delete(listener);
      },
      settled,
      released,
      cancel: () => {
        this.#tell(MACHINE_REQUEST.cancelOffer, id);
      },
    };
    // It can be aborted at any time from here on, and may be already.
    const { signal } = options;
    if (signal?.aborted) {
      batch.cancel();
      throw new ExchangeOfferError("aborted", "offer aborted");
    }
    signal?.addEventListener("abort", () => batch.cancel(), { once: true });
    if (!offered.committed) {
      // Pending: wait for a consumer, bounded by the caller's patience.
      await new Promise<void>((resolve, reject) => {
        const timeout = setTimeout(() => {
          batch.cancel();
          reject(new ExchangeOfferError("consumer-timeout", "no consumer opened events in time"));
        }, options.consumerTimeoutMs ?? DEFAULT_CONSUMER_TIMEOUT_MS);
        const onAbort = () => {
          clearTimeout(timeout);
          reject(new ExchangeOfferError("aborted", "offer aborted"));
        };
        signal?.addEventListener("abort", onAbort, { once: true });
        state.commit = () => {
          clearTimeout(timeout);
          signal?.removeEventListener("abort", onAbort);
          state.fail = undefined;
          resolve();
        };
        // The kernel could not commit it (it settles without committing).
        state.fail = (error) => {
          clearTimeout(timeout);
          signal?.removeEventListener("abort", onAbort);
          state.commit = undefined;
          reject(error);
        };
      });
    }
    // Its FIFOs are there now.
    for (const source of sources) void this.#feed(source);
    return batch;
  }

  /** Register the single output listener for as long as `signal` is live. */
  onOutput(callback: ExchangeOutputListener, options: { signal: AbortSignal }): void {
    if (this.#listener !== null && !this.#listener.signal.aborted) {
      throw new Error("an exchange output listener is already registered");
    }
    if (options.signal.aborted) return;
    this.#listener = { callback, signal: options.signal };
    this.#beginInterest();
    this.#tell(MACHINE_REQUEST.acceptOutputs, "", [1]);
    options.signal.addEventListener(
      "abort",
      () => {
        if (this.#listener?.signal === options.signal) this.#listener = null;
        for (const lease of this.#leases.values()) lease.abort.abort();
        this.#tell(MACHINE_REQUEST.acceptOutputs, "", [0]);
        this.#endInterest();
      },
      { once: true },
    );
  }

  stats(): ExchangeStats {
    return {
      sources: this.#sources.size + this.#streams.size,
      batches: this.#batches.size,
      leases: this.#leases.size,
      listener: this.#listener !== null && !this.#listener.signal.aborted,
    };
  }

  /** The kernel worker asked for bytes of a source. */
  handleRangeRequest(source: bigint, offset: bigint, length: number): void {
    const blob = this.#sources.get(source);
    if (blob === undefined) {
      this.#transport.sendRange({ type: "exchange_range", source, offset, requested: length, errno: 5 }, []);
      return;
    }
    const start = Number(offset);
    blob
      .slice(start, start + length)
      .arrayBuffer()
      .then(
        (buffer) => {
          const bytes = new Uint8Array(buffer);
          this.#transport.sendRange(
            { type: "exchange_range", source, offset, requested: length, bytes },
            [buffer],
          );
        },
        () => {
          // NotReadableError: the file changed or vanished after the offer.
          this.#transport.sendRange({ type: "exchange_range", source, offset, requested: length, errno: 5 }, []);
        },
      );
  }

  /** The kernel reported what happened. */
  handleEvents(events: readonly ExchangeEvent[]): void {
    for (const event of events) {
      switch (event.kind) {
        case "committed": {
          const state = this.#batches.get(event.batch);
          state?.commit?.();
          if (state) state.commit = undefined;
          break;
        }
        case "settled": {
          const { batch: id, status } = event;
          const state = this.#batches.get(id);
          if (state === undefined || state.settled) break;
          state.settled = true;
          state.commit = undefined;
          if (state.fail) {
            state.fail(new ExchangeOfferError("failed", status || `the batch was ${event.outcome} before it was delivered`));
            state.fail = undefined;
          }
          state.settle({ outcome: event.outcome, ...(status ? { status } : {}) });
          this.#forgetIfDone(id, state);
          break;
        }
        case "status": {
          const state = this.#batches.get(event.batch);
          if (state === undefined) break;
          state.status = event.status;
          for (const listener of state.statusListeners) listener(state.status);
          break;
        }
        case "source-released":
          this.#releaseSource(event.source);
          break;
        case "output-published":
          this.#deliverOutput(event);
          break;
        case "output-withdrawn":
          this.#leases.get(event.output)?.withdraw();
          break;
        case "consumer":
          this.#setConsumer(event.consumer);
          break;
      }
    }
  }

  /** A request whose answer nothing waits for; a failure (the kernel is gone) is not an unhandled rejection. */
  #tell(kind: number, name: string, values?: readonly number[]): void {
    this.#transport.ask(kind, name, values).catch(() => {});
  }

  #dropSources(sources: Set<bigint>): void {
    for (const source of sources) {
      this.#sources.delete(source);
      this.#dropStream(source);
    }
  }

  /** The kernel no longer reaches a stream: stop and cancel it. */
  #dropStream(source: bigint): void {
    const reader = this.#streams.get(source);
    this.#streams.delete(source);
    reader?.cancel().catch(() => {});
  }

  /** Give the FIFO of an offered stream its bytes. Each answer comes when it had room for them. */
  async #feed(source: bigint): Promise<void> {
    const reader = this.#streams.get(source);
    if (reader === undefined) return;
    const give = (bytes: Uint8Array, then: number) => this.#transport.ask(
      MACHINE_REQUEST.feedStream, "", [Number(source), bytes.byteLength, then], bytes);
    try {
      while (this.#streams.get(source) === reader) {
        let next: ReadableStreamReadResult<Uint8Array>;
        try {
          next = await reader.read();
        } catch {
          await give(new Uint8Array(0), FAILS);
          return;
        }
        if (this.#streams.get(source) !== reader) return;
        await give(next.value ?? new Uint8Array(0), next.done ? ENDS : GOES_ON);
        if (next.done) return;
      }
    } catch {
      // Released: nothing will read it.
      this.#dropStream(source);
    }
  }

  #releaseSource(source: bigint): void {
    if (this.#sources.delete(source)) {
      this.#transport.sendRange({ type: "exchange_range", source, offset: 0n, requested: 0, released: true }, []);
    }
    this.#dropStream(source);
    for (const [id, state] of this.#batches) {
      if (state.sources.delete(source) && state.sources.size === 0) {
        state.releaseResolvers.splice(0).forEach((resolve) => resolve());
        this.#forgetIfDone(id, state);
      }
    }
  }

  #forgetIfDone(id: string, state: BatchState): void {
    if (state.settled && state.sources.size === 0 && this.#batches.delete(id)) {
      this.#endInterest();
    }
  }

  /** The one read of a streamed output: the host becomes its FIFO's reader. */
  #readStream(id: string, lease: Lease, maybeRelease: () => void): ReadableStream<Uint8Array> {
    const transport = this.#transport;
    let closed = false;
    lease.openStreams++;
    const close = () => {
      if (closed) return;
      closed = true;
      lease.openStreams--;
      maybeRelease();
    };
    return new ReadableStream<Uint8Array>({
      async pull(controller) {
        try {
          // The answer comes when the guest has written something, or at the end.
          const chunk = joinPieces(await transport.ask(MACHINE_REQUEST.readOutput, id, [0, READ_CHUNK_BYTES]));
          if (chunk.byteLength > 0) {
            controller.enqueue(chunk);
            return;
          }
          const end = await transport.ask(MACHINE_REQUEST.outputEnd, id).then(
            (pieces) => new TextDecoder().decode(joinPieces(pieces)),
            (error: unknown) => {
              if (error instanceof MachineRequestError && error.errno === ERRNO.ENODATA) return null;
              throw error;
            },
          );
          const failure = streamEnd(end);
          if (failure === null) controller.close();
          else controller.error(failure);
        } catch (error) {
          controller.error(readFailure(error));
        }
        close();
      },
      cancel() {
        close();
      },
    });
  }

  #deliverOutput(event: Extract<ExchangeEvent, { kind: "output-published" }>): void {
    const { output: id, size, stream } = event;
    const listener = this.#listener;
    const lease: Lease = {
      abort: new AbortController(),
      openStreams: 0,
      scopeSettled: false,
      released: false,
      withdraw: () => {},
    };
    this.#leases.set(id, lease);
    const release = () => {
      if (lease.released) return;
      lease.released = true;
      this.#leases.delete(id);
      this.#tell(MACHINE_REQUEST.releaseOutput, id);
    };
    const maybeRelease = () => {
      if (lease.scopeSettled && lease.openStreams === 0) release();
    };
    lease.abort.signal.addEventListener("abort", release, { once: true });
    const withdrawn = new Promise<void>((resolve) => {
      lease.withdraw = () => {
        lease.released = true;
        this.#leases.delete(id);
        resolve();
      };
    });
    const transport = this.#transport;
    let streamRead = false;
    const output: ExchangeOutput = {
      id,
      name: event.name,
      kind: stream ? "stream" : "stored",
      ...(stream ? {} : { size }),
      ...(event.mimeType === "" ? {} : { mimeType: event.mimeType }),
      derivedFrom: event.derivedFrom,
      withdrawn,
      read: (range = {}) => {
        if (lease.released) throw new Error("the exchange lease on this output has ended");
        if (stream) {
          if (streamRead) throw new Error("a streamed output can be read only once");
          streamRead = true;
          return this.#readStream(id, lease, maybeRelease);
        }
        let position = range.start ?? 0;
        const end = Math.min(range.end ?? size, size);
        lease.openStreams++;
        let closed = false;
        const close = () => {
          if (closed) return;
          closed = true;
          lease.openStreams--;
          maybeRelease();
        };
        return new ReadableStream<Uint8Array>({
          async pull(controller) {
            if (position >= end) {
              controller.close();
              close();
              return;
            }
            const length = Math.min(READ_CHUNK_BYTES, end - position);
            let bytes: Uint8Array;
            try {
              bytes = joinPieces(await transport.ask(MACHINE_REQUEST.readOutput, id, [position, length]));
            } catch (error) {
              controller.error(readFailure(error));
              close();
              return;
            }
            if (bytes.byteLength === 0) {
              controller.close();
              close();
              return;
            }
            position += bytes.byteLength;
            controller.enqueue(bytes);
          },
          cancel() {
            close();
          },
        });
      },
    };
    if (listener === null || listener.signal.aborted) {
      lease.scopeSettled = true;
      release();
      return;
    }
    let returned: void | Promise<void>;
    try {
      returned = listener.callback(output, { signal: lease.abort.signal });
    } catch {
      returned = undefined;
    }
    Promise.resolve(returned).finally(() => {
      lease.scopeSettled = true;
      maybeRelease();
    });
  }
}

function readFailure(error: unknown): unknown {
  if (!(error instanceof MachineRequestError)) return error;
  return error.errno === ERRNO.ENOENT ? new Error("the exchange lease on this output has ended")
    : new Error(`exchange output read failed with errno ${error.errno}`);
}

/** How a streamed output's guest declared its end, as the host stream ends. */
function streamEnd(text: string | null): Error | null {
  if (text === null) return new Error("the guest ended the stream without declaring it complete");
  if (text === "complete") return null;
  if (text.startsWith("aborted ")) return new Error(`the guest aborted the stream: ${text.slice(8)}`);
  return new Error(`the guest ended the stream as ${JSON.stringify(text)}`);
}

function offerFailure(errno: number): ExchangeOfferError {
  switch (errno) {
    case ERRNO.ENXIO:
      return new ExchangeOfferError("unavailable", "this machine has no exchange agent and no consumer");
    case ERRNO.ENOSPC:
      return new ExchangeOfferError("quota", "the machine's exchange limits are reached");
    case ERRNO.EINVAL:
    case ERRNO.EEXIST:
      return new ExchangeOfferError("invalid-name", "the kernel refused a name or entry");
    default:
      return new ExchangeOfferError("failed", `the kernel refused the offer (errno ${errno})`);
  }
}
