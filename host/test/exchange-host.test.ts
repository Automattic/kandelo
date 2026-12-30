import { describe, expect, it } from "vitest";
import { encodeOffer, ExchangeSourceCache, readConsumer, readExchangeEvents, readOffered } from "../src/shared/exchange-host";
import { RecordWriter } from "../src/shared/request-record";

const text = (s: string) => new TextEncoder().encode(s);
const BATCH = "0192f3a1-7c4e-7a2b-8f00-3c1d9e5b4a10";

/** A record of the kernel. */
function record(write: (record: RecordWriter) => void): Uint8Array {
  const writer = new RecordWriter();
  write(writer);
  return writer.finish();
}

describe("exchange records", () => {
  it("writes the entries of an offer as the kernel reads them", () => {
    const body = encodeOffer([{
      kind: "file", source: 42n, size: 9, path: ["dir", "a.txt"], mtimeMs: -1500, index: 7, mimeType: "text/plain",
    }]);
    const view = new DataView(body.buffer);
    expect(view.getUint32(0, true)).toBe(body.byteLength - 4);
    expect(body[4]).toBe(1);
    expect(view.getBigUint64(5, true)).toBe(42n);
    expect(view.getBigUint64(13, true)).toBe(9n);
    expect(view.getBigInt64(21, true)).toBe(-1500n);
    expect(view.getUint32(29, true)).toBe(7);
    expect(Array.from(body.subarray(33))).toEqual([
      2, 0, 0, 0, 3, 0, 0, 0, ...text("dir"), 5, 0, 0, 0, ...text("a.txt"),
      10, 0, 0, 0, ...text("text/plain"), 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    const undated = { kind: "file", source: 1n, size: 1, path: ["a"], mtimeMs: Number.NaN, index: 0 } as const;
    expect(() => encodeOffer([undated])).toThrow(RangeError);
  });

  it("reads the answer to an offer in pieces of any size", () => {
    const answer = record((out) => { out.byte(1); out.text(BATCH); out.text("first"); out.text("second"); });
    const expected = { committed: true, batch: BATCH, entries: ["first", "second"] };
    expect(readOffered([answer])).toEqual(expected);
    expect(readOffered([answer.subarray(0, 9), answer.subarray(9)])).toEqual(expected);
  });

  it("reads every event and refuses what it does not know", () => {
    const events = record((out) => {
      out.byte(7); out.byte(3); out.byte(1); out.byte(1); out.word(-3 >>> 0);
      out.byte(1); out.text(BATCH);
      out.byte(3); out.text(BATCH); out.text("half");
      out.byte(2); out.text(BATCH); out.byte(1); out.text("done");
      out.byte(4); out.number(5);
      out.byte(5); out.text("out"); out.byte(0); out.number(3); out.text("a"); out.text(""); out.word(1); out.text(BATCH);
      out.byte(6); out.text("out");
    });
    expect(readExchangeEvents([events])).toEqual([
      { kind: "consumer", consumer: { state: "starting", activation: "on-demand", lastFailure: { exitStatus: -3 } } },
      { kind: "committed", batch: BATCH },
      { kind: "status", batch: BATCH, status: "half" },
      { kind: "settled", batch: BATCH, outcome: "removed", status: "done" },
      { kind: "source-released", source: 5n },
      {
        kind: "output-published", output: "out", stream: false, size: 3, name: "a", mimeType: "", derivedFrom: [BATCH],
      },
      { kind: "output-withdrawn", output: "out" },
    ]);
    expect(readExchangeEvents([])).toEqual([]);
    expect(() => readExchangeEvents([new Uint8Array([99])])).toThrow();
    expect(() => readExchangeEvents([events.subarray(0, events.byteLength - 1)])).toThrow();
    expect(readConsumer([new Uint8Array([4, 0, 0, 0, 0, 0, 0])])).toEqual({ state: "ready", activation: "off" });
  });
});

describe("exchange source cache", () => {
  it("answers EAGAIN on a miss, asks once per window, then serves hits", () => {
    const requests: Array<[bigint, bigint, number]> = [];
    let answers = 0;
    const cache = new ExchangeSourceCache(() => { answers++; }, 8);
    cache.requestRange = (...request) => { requests.push(request); };
    const dest = new Uint8Array(4);
    expect(cache.read(1n, 0n, dest)).toBe(-11);
    expect(cache.read(1n, 0n, dest)).toBe(-11);
    expect(requests).toEqual([[1n, 0n, 8]]);
    cache.fulfill(1n, 0n, 8, text("abcdefgh"));
    expect(cache.read(1n, 0n, dest)).toBe(4);
    expect(new TextDecoder().decode(dest)).toBe("abcd");
    expect(cache.read(1n, 6n, dest)).toBe(2);
    expect(cache.read(1n, 8n, dest)).toBe(-11);
    expect(requests.at(-1)).toEqual([1n, 8n, 8]);
    expect(answers, "the kernel hears of it").toBe(1);
    cache.fail(1n);
    expect(answers).toBe(2);
  });

  it("treats a source shorter than requested as an I/O error and remembers failures", () => {
    const cache = new ExchangeSourceCache(() => {}, 8);
    const dest = new Uint8Array(4);
    cache.read(2n, 0n, dest);
    cache.fulfill(2n, 0n, 8, text("ab"));
    expect(cache.read(2n, 0n, dest)).toBe(2);
    expect(cache.read(2n, 2n, dest)).toBe(-5);
    cache.fail(3n);
    expect(cache.read(3n, 0n, dest)).toBe(-5);
    cache.release(3n);
    expect(cache.read(3n, 0n, dest)).toBe(-11);
  });
});
