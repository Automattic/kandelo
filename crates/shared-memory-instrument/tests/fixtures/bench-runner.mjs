import * as G from '../../../../host/src/generated/program-extensions.ts';
// Translator micro-benchmark. Run only in a disposable Worker; it returns
// copied timings and checksums, never guest storage. The grouped build gets
// a fixed protocol address space: root, scratch and replica in physical
// pages 1-3, and virtual page i mapped read/write to physical page 8 + i.
const P = 65536, ROOT = P, SCRATCH = 2 * P, REPLICA = 3 * P, FRAME0 = 8;
const KERNELS = [
  ['loadstore', e => e.loadstore(128)],
  ['word copy 64 B', e => e.copies(128, 64)],
  ['word copy 4 KiB', e => e.copies(128, 4096)],
  ['bulk copy 64 B', e => e.bulk_copies(128, 64)],
  ['bulk copy 4 KiB', e => e.bulk_copies(128, 4096)],
  ['pointer chase', e => e.chase(4_000_000)],
  ['interpreter', e => e.interp(2_000_000)],
  ['rigid bodies', e => e.bodies(400)],
  ['decoder', e => e.decode(200)],
  ['hash lookup', e => e.hlookup(4_000_000)],
];

async function ordinary(bytes, pages) {
  const memory = new WebAssembly.Memory({ initial: pages, maximum: pages, shared: true });
  return (await WebAssembly.instantiate(bytes, { env: { memory } })).instance.exports;
}

async function grouped(bytes, pages) {
  const memory = new WebAssembly.Memory({ initial: FRAME0 + pages, maximum: FRAME0 + pages, shared: true });
  const words = new Uint32Array(memory.buffer);
  words[ROOT / 4] = pages; words[ROOT / 4 + 1] = pages; words[ROOT / 4 + 2] = P;
  words[(ROOT + G.MEMORY_GROUP_ROOT_RUN) / 4] = 1;
  for (let page = 0; page < pages; page++) words[ROOT / 4 + 16 + page] = (FRAME0 + page) * P | 3;
  const control = new Uint32Array(memory.buffer, REPLICA, G.MEMORY_GROUP_REPLICA_BYTES / 4);
  control[G.MEMORY_GROUP_REPLICA_RUN / 4] = 1;
  control[G.MEMORY_GROUP_REPLICA_ROOT / 4] = ROOT;
  control[G.MEMORY_GROUP_REPLICA_MAGIC_OFFSET / 4] = G.MEMORY_GROUP_REPLICA_MAGIC;
  const imports = { [G.MEMORY_GROUP_MODULE]: { memory }, [G.MEMORY_GROUP_GROWTH_MODULE]: {
    [G.MEMORY_GROUP_GROWTH_IMPORT]: () => { throw Error('Unexpected kernel growth in the benchmark'); } } };
  const e = (await WebAssembly.instantiate(bytes, imports)).instance.exports;
  e.__vm_root.value = ROOT; e.__vm_scratch.value = SCRATCH; e.__vm_replica.value = REPLICA;
  e.__vm_initialize(1);
  return e;
}

function median(values) {
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[sorted.length >> 1];
}

/** Times each kernel `rounds` times per build, alternating builds so both
 * see the same machine load; returns medians in milliseconds. */
export async function bench(ordinaryBytes, groupedBytes, { pages = 64, rounds = 7, only } = {}) {
  const builds = { ordinary: await ordinary(ordinaryBytes, pages), grouped: await grouped(groupedBytes, pages) };
  for (const e of Object.values(builds)) { e.setup(); e.setup2(); }
  const results = [];
  for (const [name, run] of KERNELS) {
    if (only && !only.includes(name)) continue;
    const times = { ordinary: [], grouped: [] }, sums = {};
    for (const e of Object.values(builds)) run(e); // warm-up: tier up before timing
    for (let round = 0; round < rounds; round++) {
      for (const [build, e] of Object.entries(builds)) {
        const start = performance.now();
        sums[build] = run(e) >>> 0;
        times[build].push(performance.now() - start);
      }
    }
    if (sums.ordinary !== sums.grouped) throw Error(`${name}: checksums differ (${sums.ordinary} vs ${sums.grouped})`);
    const o = median(times.ordinary), g = median(times.grouped);
    results.push({ name, ordinaryMs: +o.toFixed(2), groupedMs: +g.toFixed(2), ratio: +(g / o).toFixed(2), checksum: sums.grouped });
  }
  return results;
}
