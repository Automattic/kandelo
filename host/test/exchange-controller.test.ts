/**
 * ExchangeController against a scripted kernel worker: the host side's
 * bookkeeping must end with nothing held, whatever order the kernel reports
 * things in and however the embedder treats outputs.
 */
import { describe, expect, it } from "vitest";
import { ExchangeController, ExchangeOfferError } from "../src/owner/exchange-controller";
import type { ExchangeEvent } from "../src/shared/exchange-host";
import { ERRNO, COMPUTER_REQUEST_WIRE } from "../src/generated/abi";
import { COMPUTER_REQUEST, ComputerRequestError, RecordWriter } from "../src/shared/request-record";

const id = (n: number) => `id-${n}`;
const text = (s: string) => new TextEncoder().encode(s);
const { ends: ENDS } = COMPUTER_REQUEST_WIRE.exchange;

interface Asked { kind: number; name: string; values: readonly number[] }

function scriptedKernel(offer: { committed: boolean }) {
  const requests: Asked[] = [];
  let following = 0;
  const released: bigint[] = [];
  /** An input FIFO: requests to feed it wait for `makeRoom`. */
  const fifo = { fed: "", ended: false, makeRoom: () => {}, failure: 0 };
  /** What a streamed output's writer wrote; an empty chunk is the end. */
  const chunks: Uint8Array[] = [];
  let wakeReader = () => {};
  let outputEnd: string | null = null;
  const controller = new ExchangeController({
    async ask(kind, name, values = [], body) {
      requests.push({ kind, name, values });
      switch (kind) {
        case COMPUTER_REQUEST.offerFiles: {
          const answer = new RecordWriter();
          answer.byte(offer.committed ? 1 : 0);
          answer.text(id(1));
          return [answer.finish()];
        }
        case COMPUTER_REQUEST.readOutput:
          if (name === id(5)) return values[0] === 0 ? [text("bytes")] : [];
          while (chunks.length === 0) await new Promise<void>((resolve) => { wakeReader = resolve; });
          return [chunks.shift()!];
        case COMPUTER_REQUEST.outputEnd:
          if (outputEnd === null) throw new ComputerRequestError("no end", ERRNO.ENODATA);
          return [text(outputEnd)];
        case COMPUTER_REQUEST.feedStream:
          await new Promise<void>((resolve) => { fifo.makeRoom = resolve; });
          if (fifo.failure !== 0) throw new ComputerRequestError("gone", fifo.failure);
          fifo.fed += new TextDecoder().decode(body);
          fifo.ended = values[2] === ENDS;
          return [];
        default:
          return [];
      }
    },
    follow() {
      following++;
      return () => { following--; };
    },
    sendRange(message) {
      if (message.released) released.push(message.source);
    },
  });
  const write = (chunk: Uint8Array) => { chunks.push(chunk); wakeReader(); };
  return {
    controller,
    requests,
    released,
    fifo,
    write,
    follows: () => following === 1,
    notify: (...events: ExchangeEvent[]) => controller.handleEvents(events),
    finish(end: string | null) {
      outputEnd = end;
      write(new Uint8Array(0));
    },
  };
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("ExchangeController", () => {
  it("resolves released when source releases follow the settlement", async () => {
    const { controller, notify } = scriptedKernel({ committed: true });
    const batch = await controller.offer([{ name: "a.txt", source: new Blob(["a"]) }]);
    expect(controller.stats()).toMatchObject({ sources: 1, batches: 1 });

    // The kernel's order: the settlement, then the releases it caused.
    notify(
      { kind: "settled", batch: id(1), outcome: "removed", status: "done" },
      { kind: "source-released", source: 1n },
    );
    await expect(batch.settled).resolves.toEqual({ outcome: "removed", status: "done" });
    await batch.released;
    expect(controller.stats()).toMatchObject({ sources: 0, batches: 0 });
  });

  it.each([true, false])("cancels an offer that is aborted while the kernel makes it, committed %s", async (committed) => {
    const { controller, requests, notify } = scriptedKernel({ committed });
    const abort = new AbortController();
    const offer = controller.offer([{ name: "a.txt", source: new Blob(["a"]) }], { signal: abort.signal });
    abort.abort();
    await expect(offer).rejects.toMatchObject({ reason: "aborted" });
    expect(requests.filter((request) => request.kind === COMPUTER_REQUEST.cancelOffer)).toHaveLength(1);
    notify(
      { kind: "settled", batch: id(1), outcome: "cancelled", status: "" },
      { kind: "source-released", source: 1n },
    );
    await flush();
    expect(controller.stats()).toMatchObject({ sources: 0, batches: 0 });
  });

  it("cancels a batch no consumer takes in time and holds nothing after", async () => {
    const { controller, requests, notify, follows } = scriptedKernel({ committed: false });
    await expect(
      controller.offer([{ name: "a.txt", source: new Blob(["a"]) }], { consumerTimeoutMs: 10 }),
    ).rejects.toSatisfy(
      (error) => error instanceof ExchangeOfferError && error.reason === "consumer-timeout",
    );
    expect(requests.some((request) => request.kind === COMPUTER_REQUEST.cancelOffer)).toBe(true);
    notify(
      { kind: "settled", batch: id(1), outcome: "cancelled", status: "" },
      { kind: "source-released", source: 1n },
    );
    await flush();
    expect(controller.stats()).toMatchObject({ sources: 0, batches: 0 });
    expect(follows()).toBe(false);
  });

  it("feeds a stream input only as the kernel has room", async () => {
    const kernel = scriptedKernel({ committed: true });
    let enqueue!: (chunk: Uint8Array) => void;
    let finish!: () => void;
    const source = new ReadableStream<Uint8Array>({
      start(controller) {
        enqueue = (chunk) => controller.enqueue(chunk);
        finish = () => controller.close();
      },
    });
    await kernel.controller.offer([{ name: "feed", source }]);
    enqueue(text("abcd"));
    enqueue(text("ef"));
    finish();
    await flush();
    const asked = () => kernel.requests.filter(({ kind }) => kind === COMPUTER_REQUEST.feedStream).length;
    expect(asked(), "the second chunk waits for the first").toBe(1);
    kernel.fifo.makeRoom();
    await flush();
    expect([kernel.fifo.fed, asked()]).toEqual(["abcd", 2]);
    kernel.fifo.makeRoom();
    await flush();
    kernel.fifo.makeRoom();
    await flush();
    expect(kernel.fifo).toMatchObject({ fed: "abcdef", ended: true });
  });

  it("cancels a stream input that no program can read", async () => {
    const kernel = scriptedKernel({ committed: true });
    let cancelled = false;
    const source = new ReadableStream<Uint8Array>({
      start: (controller) => controller.enqueue(text("x")),
      cancel() { cancelled = true; },
    });
    await kernel.controller.offer([{ name: "feed", source }]);
    await flush();
    kernel.fifo.failure = ERRNO.ENOENT;
    kernel.fifo.makeRoom();
    await flush();
    expect(cancelled).toBe(true);
  });

  it("cancels a stream input the kernel released", async () => {
    const kernel = scriptedKernel({ committed: true });
    let cancelled = false;
    const source = new ReadableStream<Uint8Array>({ cancel() { cancelled = true; } });
    await kernel.controller.offer([{ name: "feed", source }]);
    kernel.notify({ kind: "source-released", source: 1n });
    await flush();
    expect(cancelled).toBe(true);
    expect(kernel.controller.stats().sources).toBe(0);
  });

  it.each([
    ["complete", null],
    ["aborted disk full", "the guest aborted the stream: disk full"],
    [null, "the guest ended the stream without declaring it complete"],
  ] as const)("reads a streamed output once and ends it as declared (%s)", async (end, failure) => {
    const kernel = scriptedKernel({ committed: true });
    const listening = new AbortController();
    let read: Promise<string> | undefined;
    let secondRead: unknown;
    kernel.controller.onOutput(
      (output) => {
        expect(output.kind).toBe("stream");
        expect(output.size).toBeUndefined();
        read = new Response(output.read()).text();
        try {
          output.read();
        } catch (error) {
          secondRead = error;
        }
        return read.then(() => {}, () => {});
      },
      { signal: listening.signal },
    );
    kernel.notify({ kind: "output-published", output: id(6), stream: true, size: 0, name: "s", mimeType: "", derivedFrom: [] });
    expect(secondRead).toBeInstanceOf(Error);
    await flush();
    kernel.write(text("part one, "));
    await flush();
    kernel.write(text("part two"));
    kernel.finish(end);
    if (failure === null) await expect(read).resolves.toBe("part one, part two");
    else await expect(read).rejects.toThrow(failure);
    await flush();
    expect(kernel.requests.some((request) => request.kind === COMPUTER_REQUEST.releaseOutput)).toBe(true);
    listening.abort();
  });

  it("rejects a waiting offer at once when its batch settles without committing", async () => {
    const { controller, notify } = scriptedKernel({ committed: false });
    const offered = controller.offer([{ name: "a.txt", source: new Blob(["a"]) }], { consumerTimeoutMs: 60_000 });
    await flush();
    notify({ kind: "settled", batch: id(1), outcome: "cancelled", status: "failed: could not create the batch" });
    await expect(offered).rejects.toSatisfy(
      (error) => error instanceof ExchangeOfferError && error.reason === "failed"
        && error.message === "failed: could not create the batch",
    );
  });

  it("follows events until a settled batch has also released its sources", async () => {
    const { controller, notify, follows, released } = scriptedKernel({ committed: true });
    await controller.offer([{ name: "a.txt", source: new Blob(["a"]) }]);
    notify({ kind: "settled", batch: id(1), outcome: "removed", status: "done" });
    expect(follows(), "still waiting for the source release").toBe(true);
    notify({ kind: "source-released", source: 1n });
    expect(follows()).toBe(false);
    expect(released, "the kernel Worker forgets its bytes").toEqual([1n]);
  });

  it("releases an output nobody listens for at once", async () => {
    const { controller, requests, notify } = scriptedKernel({ committed: true });
    notify({ kind: "output-published", output: id(5), stream: false, size: 5, name: "o", mimeType: "", derivedFrom: [] });
    expect(requests).toContainEqual({ kind: COMPUTER_REQUEST.releaseOutput, name: id(5), values: [] });
    expect(controller.stats().leases).toBe(0);
  });

  it("holds an output's lease until the listener settles and its streams close", async () => {
    const { controller, requests, notify } = scriptedKernel({ committed: true });
    const listening = new AbortController();
    let finish!: () => void;
    let read!: ReadableStream<Uint8Array>;
    controller.onOutput(
      (output) => {
        read = output.read();
        return new Promise<void>((resolve) => (finish = resolve));
      },
      { signal: listening.signal },
    );
    notify({ kind: "output-published", output: id(5), stream: false, size: 5, name: "o", mimeType: "", derivedFrom: [id(10)] });
    const released = () => requests.some((request) => request.kind === COMPUTER_REQUEST.releaseOutput);

    expect(await new Response(read).text()).toBe("bytes");
    await flush();
    expect(released(), "the listener has not settled").toBe(false);
    finish();
    await flush();
    expect(released()).toBe(true);
    expect(controller.stats().leases).toBe(0);
    listening.abort();
  });
});
