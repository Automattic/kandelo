import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { fillMemoryBytes, MEMORY_FILL32_WASM, MEMORY_FILL32_WAT } from "../src/program/memory-fill";

const PAGE = 65536;

function patterned(memory: WebAssembly.Memory): Uint8Array {
  const bytes = new Uint8Array(memory.buffer);
  for (let i = 0; i < bytes.length; i++) bytes[i] = (i * 31 + 7) & 0xff;
  return bytes;
}

function expectFilled(memory: WebAssembly.Memory, address: number, length: number, value: number) {
  const bytes = new Uint8Array(memory.buffer);
  for (let i = 0; i < bytes.length; i++) {
    const inside = i >= address && i < address + length;
    const want = inside ? value : (i * 31 + 7) & 0xff;
    if (bytes[i] !== want) throw new Error(`byte ${i}: ${bytes[i]} != ${want}`);
  }
}

describe("fillMemoryBytes", () => {
  it("embeds exactly the assembled WAT source", () => {
    const dir = mkdtempSync(join(tmpdir(), "memory-fill-"));
    try {
      writeFileSync(join(dir, "fill.wat"), MEMORY_FILL32_WAT);
      execFileSync("wat2wasm", ["--enable-threads", join(dir, "fill.wat"), "-o", join(dir, "fill.wasm")]);
      expect([...readFileSync(join(dir, "fill.wasm"))]).toEqual([...MEMORY_FILL32_WASM]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it.each([
    ["small", 100, 37],
    ["at the Wasm threshold", 5000, 4096],
    ["large and unaligned", 3 * PAGE + 13, 5 * PAGE + 999],
  ])("fills a %s range of shared memory and nothing else", (_name, address, length) => {
    const memory = new WebAssembly.Memory({ initial: 10, maximum: 16, shared: true });
    patterned(memory);
    fillMemoryBytes(memory, address, length, 0);
    expectFilled(memory, address, length, 0);
    fillMemoryBytes(memory, address, length, 0xa5);
    expectFilled(memory, address, length, 0xa5);
  });

  it("fills up to the last byte after the memory grows", () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 4, shared: true });
    fillMemoryBytes(memory, 0, PAGE, 0);
    memory.grow(2);
    patterned(memory);
    fillMemoryBytes(memory, PAGE, 2 * PAGE, 0x3c);
    expectFilled(memory, PAGE, 2 * PAGE, 0x3c);
  });

  it("falls back for a non-shared memory", () => {
    const memory = new WebAssembly.Memory({ initial: 2 });
    patterned(memory);
    fillMemoryBytes(memory, 17, PAGE, 0);
    expectFilled(memory, 17, PAGE, 0);
  });
});
