// Shared harness for the segmented-stack prototype. Plain script (no module
// syntax) so the identical source runs in a Node worker_threads worker (eval)
// and a browser dedicated Worker (Blob URL). WHY JS: it must run inside the
// browser and Node hosts themselves.

const SAVE_BASE = 65536;

function expectedRec(n) {
  let r = 0;
  for (let i = 1; i <= n; i++) r = (Math.imul(r, 31) + i) | 0;
  return r;
}

function fnv1a(bytes) {
  let h = 0x811c9dc5;
  for (let i = 0; i < bytes.length; i++) h = Math.imul(h ^ bytes[i], 0x01000193) >>> 0;
  return h.toString(16).padStart(8, "0");
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const errStr = (e) => `${e && e.name}: ${e && e.message}`;

async function instantiate(bytes) {
  const { instance } = await WebAssembly.instantiate(bytes, {});
  return instance.exports;
}

async function warm(x) {
  // Shallow, hot recursion to move both functions to the engines' optimizing
  // tiers before measuring (browser-support.md#engine-stack-depth).
  for (let round = 0; round < 2; round++) {
    for (let i = 0; i < 2000; i++) x.plain(500);
    x.bench_seg(500, 2000, 1 << 30);
    await sleep(50);
  }
}

async function workerHandle(msg) {
  const bytes = new Uint8Array(msg.bytes);
  const env = {
    wasmFnv1a: fnv1a(bytes),
    wasmBytes: bytes.length,
    crossOriginIsolated: typeof crossOriginIsolated === "boolean" ? crossOriginIsolated : null,
  };
  const x = await instantiate(bytes);
  if (msg.cmd === "probe") {
    await warm(x);
    try {
      const got = x.plain(msg.depth);
      return { env, ok: true, correct: got === expectedRec(msg.depth) };
    } catch (e) {
      return { env, ok: false, err: errStr(e) };
    }
  }
  if (msg.cmd === "deep") {
    // Deliberately cold (no warm-up): the budget must also hold in low tiers.
    const runs = [];
    for (const depth of msg.depths) {
      const t0 = performance.now();
      try {
        const got = x.run(depth, msg.budget);
        const ms = performance.now() - t0;
        runs.push({
          depth, ok: true, ms,
          correct: got === expectedRec(depth),
          got, want: expectedRec(depth),
          segments: x.stats_segments(),
          rewinds: x.stats_rewinds(),
          maxSavedBytes: x.stats_max_sp() - SAVE_BASE,
          drained: x.stats_sp() === SAVE_BASE && x.stats_state() === 0,
        });
      } catch (e) {
        runs.push({ depth, ok: false, err: errStr(e), ms: performance.now() - t0 });
      }
    }
    return { env, runs };
  }
  if (msg.cmd === "bench") {
    const { depth, iters, budget, trials } = msg;
    await warm(x);
    const plainNs = [], segNs = [];
    let same = true;
    for (let t = 0; t < trials; t++) {
      const order = t % 2 === 0 ? ["plain", "seg"] : ["seg", "plain"];
      const acc = {};
      for (const which of order) {
        const t0 = performance.now();
        acc[which] = which === "plain"
          ? x.bench_plain(depth, iters)
          : x.bench_seg(depth, iters, budget);
        const ns = ((performance.now() - t0) * 1e6) / (depth * iters);
        (which === "plain" ? plainNs : segNs).push(ns);
      }
      same = same && acc.plain === acc.seg;
    }
    return { env, plainNs, segNs, resultsMatch: same };
  }
  throw new Error(`unknown cmd ${msg.cmd}`);
}

// ---- driver (runs on Node's main thread or a browser page) ----------------

const median = (a) => { const s = [...a].sort((p, q) => p - q); return s[s.length >> 1]; };

async function inFreshWorker(spawn, msg, timeoutMs = 300000) {
  const w = spawn();
  let timer;
  try {
    return await Promise.race([
      w.call(msg),
      new Promise((_, rej) => { timer = setTimeout(() => rej(new Error("worker timeout")), timeoutMs); }),
    ]);
  } finally {
    clearTimeout(timer);
    w.terminate();
  }
}

async function runSuite(spawn, bytesBuf, cfg) {
  const out = { cfg };
  // Baseline: largest depth of $plain that survives, one probe per fresh
  // worker+module, after warm-up.
  const probes = [];
  const probe = async (depth) => {
    let r;
    try {
      r = await inFreshWorker(spawn, { cmd: "probe", depth, bytes: bytesBuf.slice(0) });
    } catch (e) {
      r = { ok: false, err: `worker died: ${errStr(e)}` };
    }
    probes.push({ depth, ok: r.ok, correct: r.correct, err: r.err });
    console.log(`probe ${depth} ok=${r.ok} correct=${r.correct} ${r.err || ""}`);
    if (r.env) out.env = r.env;
    return r.ok && r.correct;
  };
  let lo = 0, hi = 0;
  for (let d = 1024; d <= cfg.probeCap; d *= 2) {
    if (await probe(d)) lo = d; else { hi = d; break; }
  }
  if (hi === 0) {
    out.baseline = { maxOk: lo, capped: true };
  } else {
    while (hi - lo > Math.max(16, Math.floor(lo * 0.01))) {
      const mid = Math.floor((lo + hi) / 2);
      if (await probe(mid)) lo = mid; else hi = mid;
    }
    out.baseline = { maxOk: lo, firstFail: hi, failure: probes.find((p) => !p.ok)?.err };
  }
  out.probes = probes;

  console.log(`baseline ${JSON.stringify(out.baseline)}`);
  // Check 1: segmented recursion beyond the baseline.
  out.deep = await inFreshWorker(spawn, {
    cmd: "deep", depths: cfg.depths, budget: cfg.budget, bytes: bytesBuf.slice(0),
  });

  console.log(`deep ${JSON.stringify(out.deep.runs)}`);
  // Check 2: fast-path cost of the budget check, staying within one segment.
  const b = await inFreshWorker(spawn, {
    cmd: "bench", depth: cfg.benchDepth, iters: cfg.benchIters, budget: cfg.budget,
    trials: cfg.benchTrials, bytes: bytesBuf.slice(0),
  });
  out.bench = {
    ...b,
    plainMedianNs: median(b.plainNs),
    segMedianNs: median(b.segNs),
    overheadPct: (median(b.segNs) / median(b.plainNs) - 1) * 100,
  };
  return out;
}

const SUITE_CFG = {
  probeCap: 1 << 25,
  budget: 256,
  depths: [100000, 1000000, 10000000],
  benchDepth: 100,
  benchIters: 500000,
  benchTrials: 9,
};
