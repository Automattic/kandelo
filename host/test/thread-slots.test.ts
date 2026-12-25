import { describe, expect, it } from "vitest";
import { CH_TOTAL_SIZE, PAGES_PER_THREAD, WASM_PAGE_SIZE as PAGE } from "../src/constants";
import { decodeThreadSlot, prepareThreadSlot, readThreadSlotLimits, threadSlotAt } from "../src/thread-slots";

// Which slot a thread gets is decided and tested in
// crates/runtime-core/src/thread_slots.rs.

function memory(initial: number, maximum = 256): WebAssembly.Memory {
  return new WebAssembly.Memory({ initial, maximum, shared: true });
}

const slotAt = (page: number, tls = { offset: page * PAGE, byteLength: PAGE }, pages = PAGES_PER_THREAD) =>
  threadSlotAt(page * PAGE, pages * PAGE, tls);

describe("thread slots", () => {
  it("reads the kernel's record", () => {
    const record = new BigUint64Array([7n, BigInt(128 * PAGE), BigInt(4 * PAGE), BigInt(128 * PAGE), 100n]);
    expect(decodeThreadSlot(new Uint8Array(record.buffer))).toEqual({
      id: 7,
      address: 128 * PAGE,
      byteLength: 4 * PAGE,
      controlOffset: 128 * PAGE,
      forkSaveOffset: 129 * PAGE,
      channelOffset: 130 * PAGE,
      tls: { offset: 128 * PAGE, byteLength: 100 },
    });
    record[1] = 1n << 60n;
    expect(() => decodeThreadSlot(new Uint8Array(record.buffer))).toThrow("outside the supported address range");
  });

  it("grows the memory only far enough to cover the slot", () => {
    const shared = memory(8);
    prepareThreadSlot(shared, slotAt(24), 4);
    expect(shared.buffer.byteLength).toBe((24 + PAGES_PER_THREAD) * PAGE);
    expect(() => prepareThreadSlot(shared, slotAt(254), 4)).toThrow();
  });

  it("clears what the slot's last owner left, and nothing after it", () => {
    const shared = memory(64);
    const tls = { offset: 28 * PAGE, byteLength: 4 * PAGE + 1 };
    const slot = slotAt(24, tls, 10);
    const bytes = new Uint8Array(shared.buffer);
    bytes.fill(0xab);
    prepareThreadSlot(shared, slot, 4);
    const cleared = (offset: number, length: number) =>
      bytes.subarray(offset, offset + length).every((byte) => byte === 0);
    expect(cleared(slot.controlOffset, PAGE)).toBe(true);
    expect(cleared(slot.forkSaveOffset, PAGE)).toBe(true);
    expect(cleared(slot.channelOffset, CH_TOTAL_SIZE)).toBe(true);
    expect(cleared(tls.offset, tls.byteLength)).toBe(true);
    expect(bytes[slot.address - 1]).toBe(0xab);
    expect(bytes[slot.address + slot.byteLength]).toBe(0xab);
  });

  it("gives a program built without TLS exports one page", () => {
    const empty = new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]).buffer;
    expect(readThreadSlotLimits(empty, 3)).toEqual({ threads: 3, tlsByteLength: PAGE, tlsAlignment: 1 });
  });
});
