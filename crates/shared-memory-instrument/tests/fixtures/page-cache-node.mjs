import { readFile } from 'node:fs/promises';
import { Worker, isMainThread, parentPort, workerData } from 'node:worker_threads';
import * as G from '../../../../host/src/generated/program-extensions.ts';
// Boundaries of the function-local page cache (see the README). Each check
// names the rule it pins; `tests/translation.rs` lists the translator
// perturbation each one catches. Disposable Workers; returns check names.
// WHY JavaScript: the checks run translated modules on a JavaScript engine,
// with a second replica in another Worker, as the Node and browser hosts do.
const P = 65536, root = P, scratch = 2 * P, replica = 3 * P, peer = 3 * P + G.MEMORY_GROUP_REPLICA_BYTES;
const FRAME_A = 4, FRAME_B = 9;

function control(memory, at) {
  const c = new Uint32Array(memory.buffer, at, G.MEMORY_GROUP_REPLICA_BYTES / 4);
  c[G.MEMORY_GROUP_REPLICA_RUN / 4] = 1;
  c[G.MEMORY_GROUP_REPLICA_ROOT / 4] = root;
  c[G.MEMORY_GROUP_REPLICA_MAGIC_OFFSET / 4] = G.MEMORY_GROUP_REPLICA_MAGIC;
}
async function instantiate(path, memory, hook, at, fresh) {
  const imports = {
    env: { hook },
    [G.MEMORY_GROUP_MODULE]: { memory },
    [G.MEMORY_GROUP_GROWTH_MODULE]: { [G.MEMORY_GROUP_GROWTH_IMPORT]: () => { throw Error('Unexpected kernel growth in page-cache fixture'); } },
  };
  const e = (await WebAssembly.instantiate(await readFile(path), imports)).instance.exports;
  e.__vm_root.value = root; e.__vm_scratch.value = scratch; e.__vm_replica.value = at; e.__vm_initialize(fresh);
  return e;
}

if (!isMainThread && workerData.peer) {
  // The second replica: spin in a cached loop until the watched word is nonzero.
  const { path, memory, address, progress, limit } = workerData;
  const e = await instantiate(path, memory, () => {}, peer, 2);
  parentPort.postMessage(e.watch(address, progress, limit));
} else {
  const path = workerData;
  const memory = new WebAssembly.Memory({ initial: 64, maximum: 128, shared: true });
  const words = new Uint32Array(memory.buffer), bytes = new Uint8Array(memory.buffer);
  // Extent: three pages. Virtual 0 -> physical 4, virtual 1 -> physical 6
  // (not adjacent; physical 5 holds a marker pattern), virtual 2 -> physical
  // 7 read-only. Entry 3 maps physical 8 but lies beyond the extent.
  words[root / 4] = 3; words[root / 4 + 1] = 32; words[root / 4 + 2] = P;
  words[(root + G.MEMORY_GROUP_ROOT_RUN) / 4] = 1;
  const pte = root / 4 + 16;
  const map = (page, frame, rights = 3) => { words[pte + page] = frame * P | rights; };
  map(0, FRAME_A); map(1, 6); map(2, 7, 1); map(3, 8);
  for (const frame of [4, 5, 6, 7, 8, FRAME_B]) {
    for (let i = 0; i < P; i++) bytes[frame * P + i] = (i * 7 + frame * 31) & 0xff;
  }
  control(memory, replica); control(memory, peer);
  let onHook = () => {};
  const e = await instantiate(path, memory, round => onHook(round), replica, 1);
  const checks = [];
  const check = (name, ok) => { if (!ok) throw Error(name); checks.push(name); };
  const trap = (name, fn) => {
    let trapped = false;
    try { fn(); } catch (error) { trapped = error instanceof WebAssembly.RuntimeError; }
    check(name, trapped);
  };
  // The model: virtual bytes through the current page table.
  const frameOf = v => words[pte + Math.floor(v / P)] & ~(P - 1);
  const vbyte = v => bytes[frameOf(v) + v % P];
  const vword = v => (vbyte(v) | vbyte(v + 1) << 8 | vbyte(v + 2) << 16 | vbyte(v + 3) << 24) >>> 0;
  const sum = (p, count, stride, read = vword) => {
    let s = 0;
    for (let i = 0; i < count; i++) s = (s + read(p + i * stride)) >>> 0;
    return s;
  };

  // Page ends: a cached access may end exactly at its page's end; one byte
  // further it must leave the slot (the next page is another frame).
  check('cached loads ending at a page end read the frame', e.sum(P - 16, 4, 4) >>> 0 === sum(P - 16, 4, 4));
  check('cached loads stepping across a page end follow the next entry', e.sum(P - 8, 8, 1) >>> 0 === sum(P - 8, 8, 1));
  check('a constant offset counts toward the page end', e.sumOffset(P - 20, 8, 1) >>> 0 === sum(P - 8, 8, 1));
  check('byte loads at the last byte and the next page', e.sum8(P - 2, 4, 1) >>> 0 === sum(P - 2, 4, 1, vbyte));
  check('i64 loads across a page end', e.sum64(P - 16, 12, 1) >>> 0 === (() => {
    let s = 0n;
    for (let i = 0; i < 12; i++) { const v = P - 16 + i; s += BigInt(vword(v)) | BigInt(vword(v + 4)) << 32n; }
    return Number(s & 0xffffffffn);
  })());
  e.fill(P - 6, 3, 4, 0xa1b2c3d4);
  check('cached stores across a page end split across frames',
    vword(P - 6) === 0xa1b2c3d4 && vword(P - 2) === 0xa1b2c3d4 && vword(P + 2) === 0xa1b2c3d4);
  check('a crossing store left the unmapped physical page alone', bytes[5 * P] === (5 * 31 & 0xff));
  check('the first access of a region may cross a page', e.sum(P - 2, 1, 4) >>> 0 === sum(P - 2, 1, 4));

  // Each fill check (an access the wrapper would refuse never enters a slot).
  trap('a cached load past the page-count limit traps', () => e.sum(3 * P - 8, 3, 4));
  trap('a cached load of a mapped entry past the limit traps', () => e.sum(3 * P, 1, 4));
  const readOnly = vword(2 * P + 8);
  trap('a cached store to a read-only page traps', () => e.fill(2 * P + 8, 2, 4, 1));
  check('the refused store left the read-only frame unchanged', vword(2 * P + 8) === readOnly);
  check('cached loads from a read-only page succeed', e.sum(2 * P + 8, 2, 4) >>> 0 === sum(2 * P + 8, 2, 4));
  map(1, 0);
  trap('a cached load of an entry with rights and no frame traps', () => e.sum(P + 8, 1, 4));
  map(1, 6);
  trap('a cached offset that carries past u32 traps', () => e.sumOffset(0xfffffff8, 1, 4));

  // Regions are entered only through their head, which empties the slots:
  // an import between two entries can remap pages.
  let expected = 0;
  onHook = round => { map(0, round % 2 ? FRAME_B : FRAME_A); };
  for (let round = 3; round > 0; round--) { expected = (expected + sum(64, 4, 4)) >>> 0; onHook(round); }
  map(0, FRAME_A);
  check('a region re-entered after an import remap reads the new frame', e.rounds(64, 4, 3) >>> 0 === expected);
  map(0, FRAME_A);
  onHook = round => { map(0, round % 2 ? FRAME_B : FRAME_A); throw Error('remapped'); };
  check('a region re-entered after an import remapped and threw reads the new frame', e.roundsCatch(64, 4, 3) >>> 0 === expected);
  // A loop that calls is not a region: each iteration sees the current entry.
  map(0, FRAME_A);
  expected = 0;
  for (let count = 4; count > 0; count--) { expected = (expected + vword(64)) >>> 0; map(0, count % 2 ? FRAME_B : FRAME_A); }
  map(0, FRAME_A);
  onHook = count => { map(0, count % 2 ? FRAME_B : FRAME_A); };
  check('a loop with a call reads the entry current at each access', e.callEach(64, 4) >>> 0 === expected);
  onHook = () => {};

  // Two replicas: the peer spins in a cached loop on a word that is zero in
  // frame A. Once it is looping, pause it, wait for its acknowledgement,
  // remap the page to frame B (nonzero there) and resume: the checkpoint
  // must empty its slots, so it reads frame B.
  map(0, FRAME_A);
  const address = 256, progress = P + 512;
  new DataView(memory.buffer).setUint32(FRAME_A * P + address, 0, true);
  new DataView(memory.buffer).setUint32(FRAME_B * P + address, 0x7e57, true);
  new DataView(memory.buffer).setUint32(6 * P + 512, 0, true);
  const peerControl = new Int32Array(memory.buffer, peer, G.MEMORY_GROUP_REPLICA_BYTES / 4);
  const worker = new Worker(new URL(import.meta.url), {
    workerData: { peer: true, path, memory, address, progress, limit: 20_000_000 }, execArgv: ['--import', 'tsx'],
  });
  const result = new Promise((resolve, reject) => { worker.once('message', resolve); worker.once('error', reject); });
  const progressWord = new Int32Array(memory.buffer, 6 * P + 512, 1);
  while (Atomics.load(progressWord, 0) === 0) Atomics.wait(progressWord, 0, 0, 10);
  const epoch = 5;
  Atomics.store(peerControl, G.MEMORY_GROUP_REPLICA_REQUEST / 4, epoch);
  while (Atomics.load(peerControl, G.MEMORY_GROUP_REPLICA_ACK / 4) !== epoch) {
    Atomics.wait(peerControl, G.MEMORY_GROUP_REPLICA_ACK / 4, Atomics.load(peerControl, G.MEMORY_GROUP_REPLICA_ACK / 4), 10);
  }
  map(0, FRAME_B);
  Atomics.store(peerControl, G.MEMORY_GROUP_REPLICA_REQUEST / 4, 0);
  Atomics.notify(peerControl, G.MEMORY_GROUP_REPLICA_REQUEST / 4);
  check('a peer paused inside a cached loop reads the remapped frame after its checkpoint', await result === 0x7e57);
  await worker.terminate();
  parentPort.postMessage({ passed: true, checks });
}
