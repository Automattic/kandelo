import { describe, expect, it } from "vitest";
import { growMemoryToCover } from "../src/process-memory";
import { WASM_PAGE_SIZE } from "../src/constants";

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
