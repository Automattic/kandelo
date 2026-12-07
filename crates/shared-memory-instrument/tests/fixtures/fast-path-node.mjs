import { readFile } from 'node:fs/promises';
import { parentPort, workerData } from 'node:worker_threads';
import * as G from '../../../../host/src/generated/program-extensions.ts';
// Boundaries of the wrappers' inline single-page path. Each check is a case
// the inline path decides by itself (it must agree with the outlined
// helper) or must hand to the outlined helper. Disposable Worker; returns
// check names only.
const P = 65536, root = P, scratch = 2 * P, replica = 3 * P;
const memory = new WebAssembly.Memory({ initial: 64, maximum: 128, shared: true });
const words = new Uint32Array(memory.buffer), bytes = new Uint8Array(memory.buffer);
// Extent: three pages. Virtual 0 -> physical 4 and virtual 1 -> physical 6
// (not adjacent), virtual 2 -> physical 7 read-only. Entry 3 maps physical
// 8 read/write but lies beyond the extent: only the extent check refuses it.
words[root / 4] = 3; words[root / 4 + 1] = 32; words[root / 4 + 2] = P;
words[(root + G.MEMORY_GROUP_ROOT_RUN) / 4] = 1;
const pte = root / 4 + 16;
words[pte] = 4 * P | 3; words[pte + 1] = 6 * P | 3; words[pte + 2] = 7 * P | 1; words[pte + 3] = 8 * P | 3;
const control = new Uint32Array(memory.buffer, replica, G.MEMORY_GROUP_REPLICA_BYTES / 4);
control[G.MEMORY_GROUP_REPLICA_RUN / 4] = 1;
control[G.MEMORY_GROUP_REPLICA_ROOT / 4] = root;
control[G.MEMORY_GROUP_REPLICA_MAGIC_OFFSET / 4] = G.MEMORY_GROUP_REPLICA_MAGIC;
// The kernel's copy-on-write break, reduced to this fixture's one spare
// frame: copy the shared frame into frame 9, point the entry at it with the
// same rights and no bit 2, and answer the physical address.
const breaks = [];
const breakCopyOnWrite = address => {
  breaks.push(address >>> 0);
  const slot = pte + (address >>> 16), entry = words[slot];
  bytes.copyWithin(9 * P, entry & -P, (entry & -P) + P);
  words[slot] = 9 * P | entry & 3;
  return 9 * P | address & (P - 1);
};
const e = (await WebAssembly.instantiate(await readFile(workerData), { [G.MEMORY_GROUP_MODULE]: { memory },
  [G.MEMORY_GROUP_GROWTH_MODULE]: { [G.MEMORY_GROUP_GROWTH_IMPORT]: () => { throw Error('Unexpected kernel growth in fast-path fixture'); } },
  [G.MEMORY_GROUP_COW_MODULE]: { [G.MEMORY_GROUP_COW_IMPORT]: breakCopyOnWrite } })).instance.exports;
e.__vm_root.value = root; e.__vm_scratch.value = scratch; e.__vm_replica.value = replica; e.__vm_initialize(1);
const checks = [];
const check = (name, ok) => { if (!ok) throw Error(name); checks.push(name); };
const trap = (name, fn) => {
  let trapped = false;
  try { fn(); } catch (error) { trapped = error instanceof WebAssembly.RuntimeError; }
  check(name, trapped);
};
const u32 = physical => new DataView(memory.buffer).getUint32(physical, true);

// Direct stores leave scratch alone; a page-crossing store stages in it.
bytes.fill(0xee, scratch, scratch + 16);
e.store32(P - 4, 0x11223344);
check('a store ending exactly at a page end is direct', u32(5 * P - 4) === 0x11223344);
check('a direct store does not touch scratch', bytes.subarray(scratch, scratch + 16).every(v => v === 0xee));
check('a load ending exactly at a page end reads the frame', e.load32(P - 4) === 0x11223344);
e.store32(P - 2, 0xa1b2c3d4);
check('a page-crossing store splits across noncontiguous frames',
  bytes[5 * P - 2] === 0xd4 && bytes[5 * P - 1] === 0xc3 && bytes[6 * P] === 0xb2 && bytes[6 * P + 1] === 0xa1);
check('a page-crossing store is staged in scratch', u32(scratch) === 0xa1b2c3d4);
check('a page-crossing load reassembles the bytes', e.load32(P - 2) >>> 0 === 0xa1b2c3d4);
e.store8(2 * P - 1, 0x5a);
check('a byte store at the last byte of a page is direct', bytes[7 * P - 1] === 0x5a && e.load8(2 * P - 1) === 0x5a);
e.store64(P - 8, 0x0102030405060708n);
check('an i64 store ending at a page end is direct', e.load64(P - 8) === 0x0102030405060708n && u32(5 * P - 8) === 0x05060708);

// The extent: the last word below it reads; the first byte past it traps
// although its entry maps a frame.
new DataView(memory.buffer).setUint32(8 * P - 4, 0xcafef00d, true);
check('a load ending exactly at the page-count limit succeeds', e.load32(3 * P - 4) >>> 0 === 0xcafef00d);
trap('a load just past the page-count limit traps', () => e.load32(3 * P));
trap('a byte load just past the page-count limit traps', () => e.load8(3 * P));
trap('a store just past the page-count limit traps', () => e.store32(3 * P, 1));
trap('an atomic load just past the page-count limit traps', () => e.atomicLoad32(3 * P));
trap('a load crossing the page-count limit traps', () => e.load32(3 * P - 2));
trap('an offset that carries past u32 traps', () => e.load32Offset4(0xfffffffd));
check('the beyond-extent frame was never written', u32(8 * P) === 0);

// The inline path compares with this instance's cached page count, which
// the outlined path re-reads. Growth publishes entry 3 (already mapped)
// by raising the count: the first access to page 3 takes the outlined path
// and refreshes the copy, and later ones stay direct.
Atomics.store(words, root / 4, 4);
check('a page below a raised page count reads', e.load32(3 * P + 4) === 0 && e.load32(3 * P) === 0);
e.store32(3 * P + 4, 0x600d);
check('a page below a raised page count takes stores', u32(8 * P + 4) === 0x600d);
// A rollback restores the cleared entry before lowering the count (the
// runtime keeps every entry at or beyond the extent clear). A copy above
// the lowered count then admits nothing: the clear entry sends the access
// to the helper, which reads the root's count and traps.
words[pte + 3] = 0; Atomics.store(words, root / 4, 3);
trap('a page at a lowered page count traps with its entry cleared', () => e.load32(3 * P + 4));
// That outlined access re-read the lowered count: a mapped entry at it no
// longer passes the inline path either.
words[pte + 3] = 8 * P | 3;
trap('after a re-read, a mapped page at the lowered count traps', () => e.load32(3 * P + 8));

// Rights: page 2 is read-only.
check('a load from a read-only page succeeds', e.load32(2 * P + 8) === 0 && e.atomicLoad32(2 * P + 8) === 0);
trap('a store to a read-only page traps', () => e.store32(2 * P + 8, 1));
trap('a byte store to a read-only page traps', () => e.store8(2 * P + 8, 1));
trap('an atomic RMW on a read-only page traps', () => e.atomicAdd32(2 * P + 8, 1));
check('refused stores left the read-only frame unchanged', u32(7 * P + 8) === 0);
words[pte + 1] = 3; // rights without a frame
trap('an entry with rights but no frame traps', () => e.load32(P + 8));
words[pte + 1] = 6 * P | 3;

// Atomics: aligned is direct, misaligned traps.
check('an aligned atomic RMW returns the previous value', e.atomicAdd32(P - 4, 1) === 0x01020304 && e.load32(P - 4) === 0x01020305);
trap('a misaligned atomic traps', () => e.atomicAdd32(P - 2, 1));

// Bindings and stop: an unbound root traps rather than reading physical
// page zero (at the entry's safe point, before the wrapper's own check);
// a stopped replica traps at its next safe point.
e.__vm_root.value = 0;
trap('an unbound root traps before any access', () => e.load32(8));
e.__vm_root.value = root;
Atomics.store(words, (replica + G.MEMORY_GROUP_REPLICA_RUN) / 4, 0);
trap('a stopped replica traps at its next safe point', () => e.load32(8));
Atomics.store(words, (replica + G.MEMORY_GROUP_REPLICA_RUN) / 4, 1);
check('a restarted replica runs again', e.load32(P - 4) === 0x01020305);
check('no access so far asked for a copy-on-write break', breaks.length === 0);

// Copy-on-write (PTE bit 2): reads stay inline on the shared frame; a
// store, an atomic read-modify-write and a notify take the outlined path,
// which breaks the page first and then uses the private frame.
words[pte] = 4 * P | 3 | 4;
check('a load from a copy-on-write page reads the shared frame without a break',
  e.load32(P - 4) === 0x01020305 && e.atomicLoad32(P - 4) === 0x01020305 && breaks.length === 0);
e.store32(8, 0x77);
check('a store to a copy-on-write page breaks it and writes the private frame',
  breaks.length === 1 && breaks[0] === 8 && u32(9 * P + 8) === 0x77 && u32(4 * P + 8) === 0);
check('a broken page then takes stores inline', (e.store32(12, 0x78), breaks.length === 1 && u32(9 * P + 12) === 0x78));
words[pte] = 4 * P | 3 | 4;
check('an atomic RMW on a copy-on-write page breaks it first',
  e.atomicAdd32(P - 4, 1) === 0x01020305 && breaks.length === 2 && u32(10 * P - 4) === 0x01020306 && u32(5 * P - 4) === 0x01020305);
words[pte] = 4 * P | 3 | 4;
check('a byte store to a copy-on-write page breaks it first', (e.store8(16, 0x5b), breaks.length === 3 && bytes[9 * P + 16] === 0x5b && bytes[4 * P + 16] === 0));
check('a notify on a private page needs no break', e.notify32(P + 8) === 0 && breaks.length === 3);
words[pte + 2] = 7 * P | 1 | 4;
check('a notify on a read-only copy-on-write page breaks it',
  e.notify32(2 * P + 8) === 0 && breaks.length === 4 && breaks[3] === 2 * P + 8 && words[pte + 2] === (9 * P | 1));
parentPort.postMessage({ passed: true, checks });
