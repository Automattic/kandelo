// Phase 1 steps 3-4 probes: overflow catchability, frame size vs locals, check ablation.
// Plain script so the same source runs in Node worker_threads and browser
// Workers. WHY JS: it must run inside the browser and Node hosts.
const errStr = (e) => `${e && e.name}: ${e && e.message}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const median = (a) => { const s = [...a].sort((p, q) => p - q); return s[s.length >> 1]; };
const VARIANTS = ["plain", "post", "full", "full_out", "pad8", "pad16", "pad32", "pad32_out"];

async function workerHandle(msg) {
  const { instance } = await WebAssembly.instantiate(new Uint8Array(msg.bytes), {});
  const x = instance.exports;
  if (msg.cmd === "overflow") {
    const out = {};
    // Reference: uncaught overflow as JS sees it.
    x.reset();
    try { x.dead0(0); out.uncaught = "returned?"; } catch (e) { out.uncaught = errStr(e); }
    out.uncaughtDepth = x.maxd();
    x.reset();
    try { out.catchAll = x.catch_overflow() === 1 ? "caught by Wasm catch_all" : "not caught (returned 0)"; }
    catch (e) { out.catchAll = `propagated to JS: ${errStr(e)}`; }
    out.catchDepth = x.maxd();
    try { x.set_lim(100); out.usableAfter = x.dead0(0) >= 0; x.set_lim(-1); } catch (e) { out.usableAfter = errStr(e); }
    return out;
  }
  if (msg.cmd === "frame") {
    const f = x[msg.fn];
    let warmErr = null;
    if (msg.warm) {
      x.set_lim(200);
      try {
        for (let round = 0; round < 3; round++) { for (let i = 0; i < 3000; i++) f(0); await sleep(50); }
      } catch (e) { warmErr = errStr(e); }
      x.set_lim(-1);
    }
    x.reset();
    let err = null;
    try { f(0); } catch (e) { err = errStr(e); }
    return { fn: msg.fn, warm: msg.warm, maxDepth: x.maxd(), err, warmErr };
  }
  if (msg.cmd === "bench") {
    const { depth, iters, trials } = msg;
    for (let round = 0; round < 3; round++) {
      for (const v of VARIANTS) x[`bench_${v}`](depth, 20000);
      await sleep(50);
    }
    const ns = Object.fromEntries(VARIANTS.map((v) => [v, []]));
    const res = {};
    for (let t = 0; t < trials; t++) {
      const order = t % 2 ? [...VARIANTS].reverse() : VARIANTS;
      for (const v of order) {
        const t0 = performance.now();
        res[v] = x[`bench_${v}`](depth, iters);
        ns[v].push(((performance.now() - t0) * 1e6) / (depth * iters));
      }
    }
    const same = VARIANTS.every((v) => res[v] === res.plain);
    const med = Object.fromEntries(VARIANTS.map((v) => [v, median(ns[v])]));
    const pct = Object.fromEntries(VARIANTS.map((v) => [v, (med[v] / med.plain - 1) * 100]));
    return { same, medianNs: med, overheadPct: pct, ns };
  }
  throw new Error(`unknown cmd ${msg.cmd}`);
}

async function inFreshWorker(spawn, msg, timeoutMs = 600000) {
  const w = spawn();
  let timer;
  try {
    return await Promise.race([w.call(msg),
      new Promise((_, rej) => { timer = setTimeout(() => rej(new Error("worker timeout")), timeoutMs); })]);
  } finally { clearTimeout(timer); w.terminate(); }
}

async function runSuite(spawn, bytesBuf, cfg) {
  const out = { cfg };
  const call = async (m) => { try { return await inFreshWorker(spawn, { ...m, bytes: bytesBuf.slice(0) }); } catch (e) { return { workerError: errStr(e) }; } };
  if (!cfg.benchOnly) {
  out.overflow = await call({ cmd: "overflow" });
  console.log(`overflow ${JSON.stringify(out.overflow)}`);
  out.frames = [];
  for (const warm of [false, true]) for (const kind of ["dead", "live"]) for (const k of cfg.K) {
    const r = await call({ cmd: "frame", fn: `${kind}${k}`, warm });
    out.frames.push(r);
    console.log(`frame ${kind}${k} warm=${warm} depth=${r.maxDepth} ${r.err || r.workerError || ""}`);
  }
  }
  out.bench = await call({ cmd: "bench", depth: cfg.benchDepth, iters: cfg.benchIters, trials: cfg.trials });
  console.log(`bench ${JSON.stringify(out.bench.overheadPct)} same=${out.bench.same}`);
  return out;
}

const SUITE_CFG = { K: [0, 8, 32, 128], benchDepth: 100, benchIters: 300000, trials: 15 };
