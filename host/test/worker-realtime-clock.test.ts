import { describe, expect, it } from "vitest";
import {
  CLOCK_INVALID_ADDRESS, CLOCK_INVALID_ARGUMENT, CLOCK_UNAVAILABLE,
} from "../src/generated/program-extensions";
import { BrowserTimeProvider, NodeTimeProvider } from "../src/vfs/time";
import { makeWorkerRealtimeClockImport } from "../src/program/main";

describe("worker realtime clock", () => {
  it.each([4, 8] as const)("uses the computer clock with %i-byte pointers", (ptrWidth) => {
    for (const provider of [new NodeTimeProvider(), new BrowserTimeProvider()]) {
      const memory = new WebAssembly.Memory({ initial: 1 });
      const read = makeWorkerRealtimeClockImport(memory, ptrWidth, provider.workerRealtimeClock);
      const offset = 16;
      const pointer = ptrWidth === 4 ? offset : BigInt(offset);
      const before = provider.clockGettime(0);
      expect(read(pointer, 0, 0)).toBe(0);
      const after = provider.clockGettime(0);
      const view = new DataView(memory.buffer);
      const nanoseconds = view.getBigInt64(offset + 8, true);
      expect(nanoseconds).toBeGreaterThanOrEqual(0n);
      expect(nanoseconds).toBeLessThan(1_000_000_000n);
      const actual = view.getBigInt64(offset, true) * 1_000_000_000n + nanoseconds;
      expect(actual).toBeGreaterThanOrEqual(BigInt(before.sec) * 1_000_000_000n + BigInt(before.nsec));
      expect(actual).toBeLessThanOrEqual(BigInt(after.sec) * 1_000_000_000n + BigInt(after.nsec));
    }
  });

  it("leaves memory untouched on fallback and invalid arguments", () => {
    const memory = new WebAssembly.Memory({ initial: 1 });
    const contents = new Uint8Array(memory.buffer).fill(0xa5);
    const fallback = makeWorkerRealtimeClockImport(memory, 4);
    const read = makeWorkerRealtimeClockImport(memory, 4, new NodeTimeProvider().workerRealtimeClock);
    expect(fallback(16, 0, 0)).toBe(CLOCK_UNAVAILABLE);
    expect(read(16, 1, 0)).toBe(CLOCK_UNAVAILABLE);
    expect(read(16, 0, 1)).toBe(CLOCK_INVALID_ARGUMENT);
    expect(read(0, 0, 0)).toBe(CLOCK_INVALID_ADDRESS);
    expect(read(contents.length - 15, 0, 0)).toBe(CLOCK_INVALID_ADDRESS);
    expect(contents.every((byte) => byte === 0xa5)).toBe(true);
  });
});
