import { describe, expect, it } from "vitest";
import { WASM_PAGE_SIZE as PAGE } from "../src/shared/constants";
import { decodeThreadSlot } from "../src/kernel/thread-slots";

// Which slot a thread gets is decided and tested in
// crates/runtime-core/src/thread_slots.rs.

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
});
