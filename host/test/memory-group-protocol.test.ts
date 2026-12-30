import { describe, expect, it } from 'vitest';
import { encodeMemoryGroupReceipt, decodeMemoryGroupReceipt, MemoryGroupProtocolFault } from '../src/shared/memory-group-protocol';

// Copied wire records only. Allocation and lifecycle authority remain in Rust.
const GENERATION = 0x8000000100000003n, SERIAL = 0xfffffffffffffff1n;

describe('copied task receipts', () => {
  const receipt = { group: 23, pid: 100, tid: 100, generation: GENERATION + 1n, serial: SERIAL };
  it('preserves unsigned serial and generation above the safe integer range', () => {
    const bytes = encodeMemoryGroupReceipt(receipt), result = decodeMemoryGroupReceipt(bytes, receipt);
    bytes.fill(0);
    expect(result).toEqual(receipt);
  });
  it('refuses another group, process, task or image generation', () => {
    for (const wrong of [{ ...receipt, group: 24 }, { ...receipt, pid: 101 },
      { ...receipt, tid: 101 }, { ...receipt, generation: GENERATION }]) {
      expect(() => decodeMemoryGroupReceipt(encodeMemoryGroupReceipt(receipt), wrong)).toThrow(MemoryGroupProtocolFault);
    }
  });
  it('refuses truncated receipts and out-of-range serials', () => {
    expect(() => decodeMemoryGroupReceipt(encodeMemoryGroupReceipt(receipt).subarray(0, 31), receipt)).toThrow(MemoryGroupProtocolFault);
    expect(() => encodeMemoryGroupReceipt({ ...receipt, serial: 1n << 64n })).toThrow(MemoryGroupProtocolFault);
  });
});
