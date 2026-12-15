// Instance-cost measurement for in-thread kernel instances.
// Usage: node --expose-gc instance-cost.mjs <kernel.wasm> [inProcess=100] [workers=20]
//
// 1. Compile kernel.wasm once, create one shared memory matching its import,
//    instantiate it N times in this isolate with stub imports, and report RSS
//    and time per instance.
// 2. Post the Module + Memory to W Workers that each instantiate once, and
//    compare their RSS against W bare Workers.
import { Worker, isMainThread, parentPort, workerData } from "node:worker_threads";
import { readFileSync } from "node:fs";
import { performance } from "node:perf_hooks";

function stubImports(module, memory) {
  const imports = {};
  for (const imp of WebAssembly.Module.imports(module)) {
    imports[imp.module] ??= {};
    if (imp.kind === "function") imports[imp.module][imp.name] = () => 0;
    else if (imp.kind === "memory") imports[imp.module][imp.name] = memory;
    else throw new Error(`unexpected import kind ${imp.kind} ${imp.module}.${imp.name}`);
  }
  return imports;
}

function memoryFor(module, bytes) {
  // Derive the memory import limits from the binary's import section.
  // WebAssembly.Module.imports has no limits, so parse the import entry.
  const lim = parseMemoryImport(bytes);
  return new WebAssembly.Memory({ initial: lim.initial, maximum: lim.maximum, shared: true });
}

function readLeb(buf, pos) {
  let result = 0, shift = 0, b;
  do { b = buf[pos++]; result |= (b & 0x7f) * 2 ** shift; shift += 7; } while (b & 0x80);
  return [result, pos];
}

function parseMemoryImport(buf) {
  let pos = 8;
  while (pos < buf.length) {
    const id = buf[pos++];
    let size; [size, pos] = readLeb(buf, pos);
    const end = pos + size;
    if (id === 2) {
      let count; [count, pos] = readLeb(buf, pos);
      for (let i = 0; i < count; i++) {
        let len; [len, pos] = readLeb(buf, pos); pos += len;
        [len, pos] = readLeb(buf, pos); pos += len;
        const kind = buf[pos++];
        if (kind === 0) { [, pos] = readLeb(buf, pos); }
        else if (kind === 1) { pos++; let f; [f, pos] = readLeb(buf, pos); let x; [x, pos] = readLeb(buf, pos); if (f & 1) [x, pos] = readLeb(buf, pos); }
        else if (kind === 2) {
          const flags = buf[pos++];
          let initial, maximum; [initial, pos] = readLeb(buf, pos);
          if (flags & 1) [maximum, pos] = readLeb(buf, pos);
          return { initial, maximum, shared: !!(flags & 2), flags };
        } else if (kind === 3) { pos += 2; }
        else if (kind === 4) { pos++; [, pos] = readLeb(buf, pos); }
      }
    }
    pos = end;
  }
  throw new Error("no memory import");
}

const mib = (b) => (b / 1048576).toFixed(2);
const settle = async () => { globalThis.gc?.(); await new Promise((r) => setTimeout(r, 200)); globalThis.gc?.(); };

if (isMainThread) {
  const path = process.argv[2];
  const N = Number(process.argv[3] ?? 100);
  const W = Number(process.argv[4] ?? 20);
  const bytes = readFileSync(path);
  const t0 = performance.now();
  const module = new WebAssembly.Module(bytes);
  const compileMs = performance.now() - t0;
  const memory = memoryFor(module, bytes);
  const lim = parseMemoryImport(bytes);
  console.log(`kernel ${path} size=${mib(bytes.length)} MiB memory import initial=${lim.initial} max=${lim.maximum} shared=${lim.shared}`);
  console.log(`compile: ${compileMs.toFixed(1)} ms`);
  const imports = stubImports(module, memory);
  // Warm one instance (runs __wasm_init_memory once on the shared memory).
  const warm = new WebAssembly.Instance(module, imports);
  const keep = [warm];
  await settle();
  const rss0 = process.memoryUsage().rss;
  const tA = performance.now();
  for (let i = 0; i < N; i++) {
    const instance = new WebAssembly.Instance(module, imports);
    keep.push(instance);
  }
  const instMs = (performance.now() - tA) / N;
  await settle();
  const rss1 = process.memoryUsage().rss;
  console.log(`in-isolate: ${N} instances, ${instMs.toFixed(3)} ms/instance, RSS +${mib(rss1 - rss0)} MiB total, ${((rss1 - rss0) / N / 1048576).toFixed(3)} MiB/instance`);
  console.log(`shared memory byteLength=${mib(memory.buffer.byteLength)} MiB (not duplicated per instance)`);

  async function spawn(count, withKernel) {
    const before = process.memoryUsage().rss;
    const workers = [];
    const ready = [];
    for (let i = 0; i < count; i++) {
      const w = new Worker(new URL(import.meta.url), { workerData: withKernel ? { module, memory, withKernel } : { withKernel } });
      workers.push(w);
      ready.push(new Promise((res, rej) => { w.once("message", res); w.once("error", rej); }));
    }
    const msgs = await Promise.all(ready);
    await settle();
    const after = process.memoryUsage().rss;
    for (const w of workers) await w.terminate();
    await settle();
    return { delta: after - before, msgs };
  }
  const bare = await spawn(W, false);
  const kern = await spawn(W, true);
  const bare2 = await spawn(W, false);
  const kern2 = await spawn(W, true);
  const bareAvg = (bare.delta + bare2.delta) / 2 / W;
  const kernAvg = (kern.delta + kern2.delta) / 2 / W;
  const instTimes = kern.msgs.concat(kern2.msgs).map((m) => m.instMs).sort((a, b) => a - b);
  console.log(`workers: bare ${mib(bareAvg)} MiB/worker, with kernel instance ${mib(kernAvg)} MiB/worker, kernel instance adds ${mib(kernAvg - bareAvg)} MiB/worker`);
  console.log(`worker instantiate median ${instTimes[instTimes.length >> 1].toFixed(3)} ms (min ${instTimes[0].toFixed(3)}, max ${instTimes.at(-1).toFixed(3)})`);
  process.exit(0);
} else {
  if (workerData.withKernel) {
    const { module, memory } = workerData;
    const t = performance.now();
    const inst = new WebAssembly.Instance(module, stubImports(module, memory));
    const instMs = performance.now() - t;
    globalThis.__keep = inst;
    parentPort.postMessage({ instMs });
  } else {
    parentPort.postMessage({ instMs: 0 });
  }
  setInterval(() => {}, 1 << 30);
}
