import { describe, expect, it, vi } from "vitest";
import {
  COLLECTION_DELAY_MS, COLLECTION_RETIRED_BYTES, copyArrayBufferInChunks, copyIntoZeroedArrayBuffer, copyProcessAddressSpace,
  createProcessMemoryRetirementPressureHook, growMemoryToCover,
} from "../src/program/process-memory";
import { WASM_PAGE_SIZE } from "../src/shared/constants";

describe("growing process memory while another thread grows it", () => {
  const shared = (initial: number, maximum: number) => new WebAssembly.Memory({ initial, maximum, shared: true });
  const pages = (memory: WebAssembly.Memory) => memory.buffer.byteLength / WASM_PAGE_SIZE;

  /** A memory another thread grows by `pages` just before this thread's first grow. */
  function racing(memory: WebAssembly.Memory, pages: number) {
    const grow = memory.grow.bind(memory);
    let raced = false;
    memory.grow = (delta) => {
      if (!raced && delta > 0) { raced = true; grow(pages); }
      return grow(delta);
    };
    return memory;
  }

  it("covers a range that still fits after the other grow", () => {
    const memory = racing(shared(2, 4), 1);
    growMemoryToCover(memory, 4 * WASM_PAGE_SIZE);
    expect(pages(memory)).toBe(4);
  });

  it("accepts a range the other grow already covered", () => {
    const memory = racing(shared(2, 4), 2);
    growMemoryToCover(memory, 3 * WASM_PAGE_SIZE);
    expect(pages(memory)).toBe(4);
  });

  it("still fails when the range is past the maximum", () => {
    expect(() => growMemoryToCover(shared(2, 4), 5 * WASM_PAGE_SIZE)).toThrow(RangeError);
  });
});

describe("copying a process address space", () => {
  it("copies across bounded view boundaries and zero chunks", () => {
    const source = new ArrayBuffer(17);
    const destination = new ArrayBuffer(17);
    new Uint8Array(source).set(
      Array.from({ length: 17 }, (_, index) => (index >> 2) % 2 ? 0 : index + 1),
    );
    copyIntoZeroedArrayBuffer(destination, source, 4);
    expect(new Uint8Array(destination)).toEqual(new Uint8Array(source));
    expect(() =>
      copyIntoZeroedArrayBuffer(new ArrayBuffer(16), source, 4)
    ).toThrow();
    expect(() => copyIntoZeroedArrayBuffer(destination, source, 0)).toThrow();
    expect(() => copyIntoZeroedArrayBuffer(destination, source, 6)).toThrow();
  });

  it("does not write the destination chunks whose source is all zero", () => {
    const source = new ArrayBuffer(12);
    const destination = new ArrayBuffer(12);
    new Uint8Array(source).set([1, 2, 3, 4], 8);
    new Uint8Array(destination).fill(0xff);
    copyIntoZeroedArrayBuffer(destination, source, 4);
    expect([...new Uint8Array(destination)]).toEqual([
      0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 2, 3, 4,
    ]);
  });

  it("copies a page that holds one non-zero byte, wherever it is", () => {
    const page = 64 * 1024;
    // Every byte of the first and last 40, which cover each position in the
    // eight-word step and the chunk's edges.
    const positions = Array.from({ length: 40 }, (_, index) => [index, page - 1 - index]).flat();
    for (const position of positions) {
      const source = new ArrayBuffer(3 * page);
      const destination = new ArrayBuffer(3 * page);
      new Uint8Array(source)[page + position] = 0x80;
      copyIntoZeroedArrayBuffer(destination, source);
      expect(Buffer.compare(Buffer.from(destination), Buffer.from(source)), `byte ${position}`).toBe(0);
    }
    // Chunks whose word count is not a multiple of eight.
    for (let word = 0; word < 11; word++) {
      const source = new ArrayBuffer(44);
      const destination = new ArrayBuffer(44);
      new Int32Array(source)[word] = 1;
      copyIntoZeroedArrayBuffer(destination, source, 44);
      expect([...new Int32Array(destination)]).toEqual([...new Int32Array(source)]);
    }
  });

  it("copies both sides of the boundary between two source views", () => {
    const page = 64 * 1024;
    const view = 64 * 1024 * 1024;
    const source = new ArrayBuffer(view + 2 * page);
    const destination = new ArrayBuffer(view + 2 * page);
    for (const offset of [0, view - 1, view, view + 2 * page - 1]) new Uint8Array(source)[offset] = 7;
    copyIntoZeroedArrayBuffer(destination, source);
    expect(Buffer.compare(Buffer.from(destination), Buffer.from(source))).toBe(0);
  });

  it("writes every destination chunk in dense mode", () => {
    const source = new ArrayBuffer(12);
    const destination = new ArrayBuffer(12);
    new Uint8Array(source).set([1, 2, 3, 4], 8);
    new Uint8Array(destination).fill(0xff);
    copyArrayBufferInChunks(destination, source, 4);
    expect(new Uint8Array(destination)).toEqual(new Uint8Array(source));
    expect(() => copyArrayBufferInChunks(new ArrayBuffer(8), source, 4)).toThrow();
    expect(() => copyArrayBufferInChunks(destination, source, 0)).toThrow();
  });

  it("selects the fork copy by mode", () => {
    const source = new ArrayBuffer(2 * WASM_PAGE_SIZE);
    new Uint8Array(source)[2 * WASM_PAGE_SIZE - 1] = 7;
    const stale = (): ArrayBuffer => {
      const buffer = new ArrayBuffer(source.byteLength);
      new Uint8Array(buffer).fill(0xff);
      return buffer;
    };
    // A non-fresh destination exposes which pages each mode wrote.
    const sparse = new Uint8Array(stale());
    copyProcessAddressSpace("sparse", sparse.buffer, source);
    expect(sparse[0]).toBe(0xff);
    expect(sparse[2 * WASM_PAGE_SIZE - 1]).toBe(7);
    const dense = new Uint8Array(stale());
    copyProcessAddressSpace("dense", dense.buffer, source);
    expect(dense).toEqual(new Uint8Array(source));
  });
});

describe("running the engine's collector", () => {
  it("collects each time enough memory has ended, once per burst", () => {
    vi.useFakeTimers();
    try {
      const half = COLLECTION_RETIRED_BYTES / 2;
      const collect = vi.fn();
      const ended = createProcessMemoryRetirementPressureHook(1, collect);
      ended(half);
      vi.advanceTimersByTime(0);
      expect(collect).not.toHaveBeenCalled();
      ended(half);
      ended(half);
      ended(half);
      vi.advanceTimersByTime(0);
      expect(collect).toHaveBeenCalledTimes(1);
      ended(half);
      vi.advanceTimersByTime(0);
      expect(collect).toHaveBeenCalledTimes(1);

      vi.clearAllTimers();
      createProcessMemoryRetirementPressureHook(0, collect)(COLLECTION_RETIRED_BYTES);
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("collects some time after processes end, however little memory they had", () => {
    vi.useFakeTimers();
    try {
      const collect = vi.fn();
      const ended = createProcessMemoryRetirementPressureHook(1, collect);
      ended(1);
      vi.advanceTimersByTime(COLLECTION_DELAY_MS - 1);
      expect(collect).not.toHaveBeenCalled();
      // This one's program is still in the module cache at the first run.
      ended(1);
      vi.advanceTimersByTime(1);
      expect(collect).toHaveBeenCalledTimes(1);
      vi.advanceTimersByTime(COLLECTION_DELAY_MS);
      expect(collect).toHaveBeenCalledTimes(2);
      // An idle computer does not collect again.
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });
});
