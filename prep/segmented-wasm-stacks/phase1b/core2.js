// Per-frame unwind cost probe. WHY JS: runs inside the browser and Node hosts.
const errStr = (e) => `${e && e.name}: ${e && e.message}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const median = (a) => { const s = [...a].sort((p, q) => p - q); return s[s.length >> 1]; };
async function workerHandle(msg) {
  const { instance } = await WebAssembly.instantiate(new Uint8Array(msg.bytes), {});
  const x = instance.exports;
  const out = {};
  for (const D of msg.depths) {
    for (const k of ["unwind_ex", "unwind_rt", "unwind_one"]) {
      for (let i = 0; i < 50; i++) x[k](D);
      await sleep(20);
      for (let i = 0; i < 50; i++) x[k](D);
      const ts = [];
      for (let t = 0; t < msg.trials; t++) {
        const reps = Math.max(1, Math.floor(msg.work / (D + 1)));
        const t0 = performance.now();
        let s = 0;
        for (let i = 0; i < reps; i++) s += x[k](D);
        ts.push(((performance.now() - t0) * 1e3) / reps); // µs per unwind
        if (k !== "unwind_one" && s !== reps * (k === "unwind_ex" ? D + 1 : D) * 4) throw new Error(`${k} saved ${s}`);
      }
      out[`${k}@${D}`] = median(ts);
    }
  }
  return out;
}
async function inFreshWorker(spawn, msg, timeoutMs = 600000) {
  const w = spawn(); let timer;
  try { return await Promise.race([w.call(msg), new Promise((_, rej) => { timer = setTimeout(() => rej(new Error("worker timeout")), timeoutMs); })]); }
  finally { clearTimeout(timer); w.terminate(); }
}
async function runSuite(spawn, bytesBuf, cfg) {
  const r = await inFreshWorker(spawn, { ...cfg, bytes: bytesBuf.slice(0) });
  const lines = [];
  for (const k of ["unwind_ex", "unwind_rt", "unwind_one"]) {
    const a = r[`${k}@${cfg.depths[0]}`], b = r[`${k}@${cfg.depths[1]}`];
    lines.push(`${k}: ${a.toFixed(2)} µs @${cfg.depths[0]}, ${b.toFixed(2)} µs @${cfg.depths[1]}, per frame ${(((b - a) / (cfg.depths[1] - cfg.depths[0])) * 1000).toFixed(1)} ns`);
  }
  console.log(lines.join(" | "));
  return { raw: r, lines };
}
const SUITE_CFG = { depths: [10, 210], trials: 9, work: 2000000 };
