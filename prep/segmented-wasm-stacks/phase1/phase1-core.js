// Phase 1 harness: fork and exceptions across segments. Plain script so the
// identical source runs in a Node worker_threads worker and a browser
// dedicated Worker. WHY JS: it must run inside the browser and Node hosts.

const SAVE_BASE = 65536;
const CHILD_PID = 4242;
const PAYLOAD = 0x1234;

// Expected result of w(N) per the uninstrumented semantics in forkex.wat.
// Returns { value } or { throws: "E" | "JS" }.
function model(N, F, C, mode, f) {
  let r, start;
  if (mode === 0) { r = 0; start = 0; }
  else if (mode === 1) {
    if (C < 0 || C > N) return { throws: "E" };
    r = PAYLOAD ^ 0x5a5a; start = C;
  } else return { throws: "JS" };
  for (let i = start; i <= N; i++) {
    if (i > start) { /* r already holds w(i-1) */ }
    if (i === F) r = (r + Math.imul(f, 7)) | 0;
    r = (Math.imul(r, 31) + i) | 0;
  }
  return { value: r };
}

function fnv1a(bytes) {
  let h = 0x811c9dc5;
  for (let i = 0; i < bytes.length; i++) h = Math.imul(h ^ bytes[i], 0x01000193) >>> 0;
  return h.toString(16).padStart(8, "0");
}
const errStr = (e) => `${e && e.name}: ${e && e.message}`;

// One process "image": instance + its fork children.
function makeProcess(module, ctx) {
  const imports = {
    env: {
      host_fork: () => {
        // Model of a Kandelo fork: a fresh instance (fresh globals, fresh
        // native stack) with a copy of the parent's linear memory.
        const child = makeProcess(module, ctx);
        const src = new Uint8Array(inst.exports.memory.buffer);
        const pages = src.length / 65536 - child.inst.exports.memory.buffer.byteLength / 65536;
        if (pages > 0) child.inst.exports.memory.grow(pages);
        new Uint8Array(child.inst.exports.memory.buffer).set(src);
        ctx.children.push(child);
        return CHILD_PID;
      },
      host_throw: () => { throw ctx.marker; },
      fork_plain: () => ctx.forkPlainValue,
    },
  };
  const inst = new WebAssembly.Instance(module, imports);
  return { inst };
}

function drained(x) {
  return x.stats_sp() === SAVE_BASE && x.stats_nsaved() === 0 &&
    x.stats_state() === 0 && x.stats_exn_null() === 1;
}

// Run one instrumented case; returns a list of failures (empty = pass).
function checkCase(module, N, budget, F, C, mode, opts = {}) {
  const ctx = { children: [], marker: { marker: Math.random() }, forkPlainValue: 0 };
  const parent = makeProcess(module, ctx).inst.exports;
  const fails = [];
  const want = (f) => model(N, F, C, mode, f);
  const forks = F >= 0 && F <= N && !(mode === 1 && (C < 0 || C > N || F < C)) && mode !== 2;
  const t0 = performance.now();
  const got = outcome(() => parent.run(N, budget, F, C, mode), ctx, parent);
  const parentMs = performance.now() - t0;
  const label = `N=${N} B=${budget} F=${F} C=${C} mode=${mode}`;
  compare(fails, `${label} parent`, got, want(CHILD_PID), parent);
  if (ctx.children.length !== (forks ? 1 : 0)) fails.push(`${label}: ${ctx.children.length} children, want ${forks ? 1 : 0}`);
  const info = { parentMs, segments: parent.stats_segments(), rewinds: parent.stats_rewinds(),
    maxSavedBytes: parent.stats_max_sp() - SAVE_BASE, got, want: want(CHILD_PID) };
  for (const child of ctx.children) {
    const cx = child.inst.exports;
    const t1 = performance.now();
    const cgot = outcome(() => (opts.lost ? cx.resume_child_lost(0) : cx.resume_child(0)), ctx, cx);
    info.childMs = performance.now() - t1;
    info.childGot = cgot; info.childWant = want(0);
    compare(fails, `${label} child`, cgot, want(0), cx);
  }
  return { fails, info };
}

function outcome(fn, ctx, x) {
  try { return { value: fn() }; }
  catch (e) {
    if (e === ctx.marker) return { throws: "JS" };
    if (e instanceof WebAssembly.Exception && e.is(x.E)) {
      return e.getArg(x.E, 0) === PAYLOAD ? { throws: "E" } : { throws: "E-bad-payload" };
    }
    return { error: errStr(e) };
  }
}

function compare(fails, label, got, want, x) {
  if (JSON.stringify(got) !== JSON.stringify(want)) {
    fails.push(`${label}: got ${JSON.stringify(got)} want ${JSON.stringify(want)}`);
  } else if (!drained(x)) {
    fails.push(`${label}: save stack not drained (sp=${x.stats_sp()} nsaved=${x.stats_nsaved()} state=${x.stats_state()})`);
  }
}

async function workerHandle(msg) {
  const bytes = new Uint8Array(msg.bytes);
  const env = { wasmFnv1a: fnv1a(bytes), wasmBytes: bytes.length };
  const module = await WebAssembly.compile(bytes);
  if (msg.cmd === "sweep") {
    const { N, budgets } = msg;
    const fails = [];
    let cases = 0, modelChecks = 0;
    // 1. Validate the JS model against the uninstrumented reference.
    for (let F = -1; F <= N; F++) for (let C = -1; C <= N; C++) for (let mode = 0; mode <= 2; mode++) {
      const ctx = { children: [], marker: {}, forkPlainValue: 77 };
      const x = makeProcess(module, ctx).inst.exports;
      const got = outcome(() => x.run_plain(N, F, C, mode), ctx, x);
      const want = model(N, F, C, mode, 77);
      modelChecks++;
      if (JSON.stringify(got) !== JSON.stringify(want)) fails.push(`model N=${N} F=${F} C=${C} mode=${mode}: plain ${JSON.stringify(got)} model ${JSON.stringify(want)}`);
    }
    // 2. Instrumented: every fork site x every catch site x leaf mode x budget.
    for (const budget of budgets) for (let F = -1; F <= N; F++) for (let C = -1; C <= N; C++) for (let mode = 0; mode <= 2; mode++) {
      cases++;
      fails.push(...checkCase(module, N, budget, F, C, mode).fails);
      if (fails.length > 20) break;
    }
    return { env, modelChecks, cases, fails: fails.slice(0, 20), failCount: fails.length };
  }
  if (msg.cmd === "plainProbe") {
    const ctx = { children: [], marker: {}, forkPlainValue: 0 };
    const x = makeProcess(module, ctx).inst.exports;
    // Warm up at a depth every tier survives (WebKit's cold tier overflows
    // w_plain(500), which is 1,000 native frames through $plain_site).
    let warm = "ok";
    try { for (let i = 0; i < 2000; i++) x.run_plain(100, -1, -1, 0); } catch (e) { warm = errStr(e); }
    const got = outcome(() => x.run_plain(msg.N, -1, -1, 0), ctx, x);
    return { env, warm, got };
  }
  if (msg.cmd === "big") {
    const { N, budget, F, C, mode, lost } = msg;
    const r = checkCase(module, N, budget, F, C, mode, { lost });
    return { env, ...r };
  }
  throw new Error(`unknown cmd ${msg.cmd}`);
}

// ---- driver ---------------------------------------------------------------

async function inFreshWorker(spawn, msg, timeoutMs = 600000) {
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
  out.sweep = await inFreshWorker(spawn, { cmd: "sweep", N: cfg.sweepN, budgets: cfg.sweepBudgets, bytes: bytesBuf.slice(0) });
  console.log(`sweep ${out.sweep.cases} cases, ${out.sweep.failCount} failures`);
  out.env = out.sweep.env;
  try {
    out.plainProbe = await inFreshWorker(spawn, { cmd: "plainProbe", N: cfg.bigN, bytes: bytesBuf.slice(0) });
  } catch (e) {
    out.plainProbe = { got: { error: `probe worker failed: ${errStr(e)}` } };
  }
  console.log(`plainProbe ${JSON.stringify(out.plainProbe.got)}`);
  out.big = [];
  for (const c of cfg.bigCases) {
    let r;
    try {
      r = await inFreshWorker(spawn, { cmd: "big", N: cfg.bigN, budget: cfg.bigBudget, ...c, bytes: bytesBuf.slice(0) });
    } catch (e) {
      r = { fails: [`worker died: ${errStr(e)}`] };
    }
    out.big.push({ ...c, ...r, env: undefined });
    console.log(`big ${c.name}: ${r.fails.length ? r.fails.join("; ") : "ok"} ${r.info ? `${r.info.parentMs.toFixed(0)}ms seg=${r.info.segments}` : ""}`);
  }
  return out;
}

const BIG_N = 3000000;
const BIG_B = 256;
const SUITE_CFG = {
  sweepN: 24,
  sweepBudgets: [1, 2, 3, 7, 1000],
  bigN: BIG_N,
  bigBudget: BIG_B,
  bigCases: [
    { name: "fork at leaf", F: 0, C: -1, mode: 0 },
    { name: "fork mid-segment on return path", F: 1234567, C: -1, mode: 0 },
    { name: "fork at innermost frame of a saved segment", F: BIG_N - 101 * BIG_B + 1, C: -1, mode: 0 },
    { name: "fork at outermost frame of a saved segment", F: BIG_N - 100 * BIG_B, C: -1, mode: 0 },
    { name: "NEGATIVE CONTROL: child without trampoline state", F: 1234567, C: -1, mode: 0, lost: true },
    { name: "tag caught mid-segment far away", F: -1, C: 1234567, mode: 1 },
    { name: "tag caught at innermost frame of a saved segment", F: -1, C: BIG_N - 101 * BIG_B + 1, mode: 1 },
    { name: "tag caught at outermost frame of a saved segment", F: -1, C: BIG_N - 100 * BIG_B, mode: 1 },
    { name: "tag uncaught", F: -1, C: -1, mode: 1 },
    { name: "JS exception uncaught (identity)", F: -1, C: -1, mode: 2 },
    { name: "tag caught, then fork on return path", F: 2000000, C: 1000000, mode: 1 },
  ],
};
