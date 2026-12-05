// Grouped vs ordinary execution of the same LÖVE, on Node: the windowless
// CPU game in grouped-cpu-bench-game.ts runs as the love package's ordinary
// output and as its grouped output (memory-group backend), alternating, in
// one machine per run. Reports per-workload medians and the grouped /
// ordinary ratio. The browser counterpart is
// apps/browser-demos/test/grouped-cpu-bench.spec.ts.
//
// Run through the dev shell:
//   npx tsx benchmarks/grouped-love-cpu.ts [--pairs=3] [--rounds=2]
//     [--grouped=FILE] [--out=FILE.json]
// --grouped substitutes a grouped program (for example one translated with
// a candidate translator) for the package's love-shared.zip.
import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { KandeloImageFs } from '../images/vfs/lib/kandelo-image-fs';
import { ensureDirRecursive } from '../images/vfs/scripts/vfs-image-helpers';
import { resolveBinary } from '../host/src/binary-resolver';
import { NodeKernelHost } from '../host/src/node-kernel-host';
import { sharedMemoryProgramPath } from '../host/src/shared-memory-program';
import { extractZipEntry, parseZipCentralDirectory } from '../host/src/vfs/zip';
import { BENCH_CONF, BENCH_MAIN, BENCH_OGG, parseBench, type BenchRound } from './grouped-cpu-bench-game';

const root = resolve(import.meta.dirname, '..');
const arg = (name: string) => process.argv.find(a => a.startsWith(`--${name}=`))?.slice(name.length + 3);
const pairs = Number(arg('pairs') ?? 3), rounds = Number(arg('rounds') ?? 2);
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

function zipEntry(archive: Uint8Array, name: string): Uint8Array {
  const entry = parseZipCentralDirectory(archive).find(e => e.fileName === name);
  if (!entry) throw Error(`${name} is not in the archive`);
  return extractZipEntry(archive, entry);
}

const ordinary = new Uint8Array(readFileSync(resolveBinary('programs/love/love.wasm')));
const grouped = arg('grouped')
  ? new Uint8Array(readFileSync(arg('grouped')!))
  : zipEntry(new Uint8Array(readFileSync(resolveBinary('programs/love/love-shared.zip'))), 'program.wasm');
const examples = new Uint8Array(readFileSync(resolveBinary('programs/love/share/love-examples.zip')));

const fs = KandeloImageFs.create();
let rootfsImage: Uint8Array;
try {
  for (const path of ['/tmp', '/usr', '/usr/bin']) fs.mkdir(path, path === '/tmp' ? 0o1777 : 0o755);
  fs.writeFile('/usr/bin/love', ordinary, 0o755);
  const variant = sharedMemoryProgramPath(sha256(ordinary));
  ensureDirRecursive(fs, variant.slice(0, variant.lastIndexOf('/')));
  fs.writeFile(variant, grouped, 0o755);
  ensureDirRecursive(fs, '/root/kbench');
  fs.writeFile('/root/kbench/conf.lua', new TextEncoder().encode(BENCH_CONF), 0o644);
  fs.writeFile('/root/kbench/main.lua', new TextEncoder().encode(BENCH_MAIN), 0o644);
  fs.writeFile('/root/kbench/snd.ogg', zipEntry(examples, BENCH_OGG), 0o644);
  rootfsImage = await fs.saveImage();
} finally { fs.reset(); }

async function run(backend: 'ordinary' | 'memory-group'): Promise<BenchRound[]> {
  let stdout = '', stderr = '';
  const host = new NodeKernelHost({
    rootfsImage, maxPages: 16384, kernelMaxPages: 1024,
    experimentalMemoryGroup: { maximumPages: 16384 },
    onStdout: (_pid, bytes) => { stdout += new TextDecoder().decode(bytes); },
    onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
  });
  try {
    await host.init(Uint8Array.from(readFileSync(resolveBinary('kernel.wasm'))).buffer);
    const label = backend === 'ordinary' ? 'ordinary' : 'grouped';
    const { exit } = await host.spawnFromVfs('/usr/bin/love', ['love', '/root/kbench'], {
      executionBackend: backend, cwd: '/root/kbench',
      env: [`KBENCH_LABEL=${label}`, `KBENCH_ROUNDS=${rounds}`, 'HOME=/root', 'PATH=/usr/bin:/bin'],
    });
    const code = await exit;
    const results = parseBench(stdout);
    if (code !== 0 || results.length !== rounds) throw Error(`${label} love exited ${code}: ${stdout}\n${stderr}`);
    return results;
  } finally {
    await host.destroy();
  }
}

const all: BenchRound[] = [];
for (let pair = 0; pair < pairs; pair++) {
  for (const backend of (pair % 2 ? ['memory-group', 'ordinary'] : ['ordinary', 'memory-group']) as const) {
    const results = await run(backend);
    for (const r of results) console.log(`${r.label} round ${r.round}: lua ${r.lua} s, physics ${r.physics} s, decode ${r.decode} s`);
    all.push(...results);
  }
}
const checks = new Set(all.map(r => r.check));
if (checks.size !== 1) throw Error(`the two builds disagree on the work: ${[...checks].join(' | ')}`);
const median = (values: number[]) => { const s = [...values].sort((a, b) => a - b); return s[s.length >> 1]!; };
const summary = Object.fromEntries((['lua', 'physics', 'decode'] as const).map(work => {
  const o = median(all.filter(r => r.label === 'ordinary').map(r => r[work]));
  const g = median(all.filter(r => r.label === 'grouped').map(r => r[work]));
  return [work, { ordinary: o, grouped: g, ratio: +(g / o).toFixed(2) }];
}));
console.log(JSON.stringify({ groupedSha256: sha256(grouped), summary }, null, 2));
if (arg('out')) writeFileSync(arg('out')!, JSON.stringify({ host: 'node', pairs, rounds, groupedSha256: sha256(grouped), rounds_: all, summary }, null, 2));
