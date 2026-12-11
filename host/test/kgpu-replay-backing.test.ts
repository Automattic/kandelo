// A replay's stand-in for a memory group's backing (slice 7 J8): sized
// exactly by the replay header, and never larger than a group backing can
// be, so a malformed replay cannot make the GPU worker declare (and the
// engine charge) an oversized memory.
import { describe, expect, it } from 'vitest';
import { MEMORY_GROUP_MAXIMUM_PAGES } from '../src/generated/program-extensions';
import { ReplayBacking } from '../src/kgpu/replay-capture';

describe('ReplayBacking', () => {
  it('sizes a fresh zeroed backing to whole pages and fills it', () => {
    const backing = new ReplayBacking();
    expect(backing.memory.buffer.byteLength).toBe(0);
    expect(backing.resize(65537)).toBe(0);
    expect(backing.memory.buffer.byteLength).toBe(2 * 65536);
    expect(backing.poke(65535, Uint8Array.of(7, 9))).toBe(0);
    expect([...new Uint8Array(backing.memory.buffer, 65535, 2)]).toEqual([7, 9]);
    expect(backing.poke(2 * 65536 - 1, Uint8Array.of(1, 2))).toBe(-14);
  });

  it('refuses a backing larger than a memory group can have', () => {
    const backing = new ReplayBacking();
    expect(backing.resize(MEMORY_GROUP_MAXIMUM_PAGES * 65536 + 1)).toBe(-22);
    expect(backing.resize(-1)).toBe(-22);
    expect(backing.memory.buffer.byteLength).toBe(0);
  });
});
