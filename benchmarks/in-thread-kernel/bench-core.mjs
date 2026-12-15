// Engine-level microbenchmarks for in-thread kernel calls. Runs inside a
// Worker (Node worker_threads or a browser dedicated Worker). The caller
// passes compiled modules and the shared kernel memory.
export function runScenario(msg) {
  const { kmod, pmod, kmem, scenario, iters, startFlag } = msg;
  const pmem = new WebAssembly.Memory({ initial: 1, maximum: 65536, shared: true });
  const k = new WebAssembly.Instance(kmod, { env: { memory: kmem }, proc: { memory: pmem } }).exports;
  k.set_tid(msg.tid ?? 1);
  const viaJs = scenario === "js-wrapper";
  const imports = {
    proc: { memory: pmem },
    kernel: {
      getpid: viaJs ? () => k.getpid_locked()
        : scenario === "nolock" ? k.getpid_nolock
        : scenario === "noop" ? k.noop
        : k.getpid_locked,
      copy: k.copy_locked,
    },
  };
  const p = new WebAssembly.Instance(pmod, imports).exports;
  const run = scenario === "copy" ? (n) => p.loop_copy(n) : (n) => p.loop_getpid(n);
  run(Math.min(iters, 100000)); // warm up / tier up
  if (startFlag) {
    // Line up contending workers.
    const f = new Int32Array(startFlag);
    Atomics.add(f, 1, 1);
    while (Atomics.load(f, 0) === 0) Atomics.wait(f, 0, 0, 10);
  }
  const t0 = performance.now();
  run(iters);
  const t1 = performance.now();
  return { scenario, nsPerCall: ((t1 - t0) * 1e6) / iters };
}

// Two-thread blocking ping-pong on a word in the shared kernel memory, the
// primitive a kernel sleep/wake uses (no JS dispatch, no event loop).
// Sequence numbers: request 2i+1, reply 2i+2. spins>0 spins before waiting.
export function pingPong(msg) {
  const { kmem, role, iters, spins = 0, offset = 1024 } = msg;
  const w = new Int32Array(kmem.buffer, offset, 1);
  const waitFor = (v) => {
    for (let s = 0; s < spins; s++) if (Atomics.load(w, 0) === v) return;
    for (;;) { const cur = Atomics.load(w, 0); if (cur === v) return; Atomics.wait(w, 0, cur); }
  };
  const t0 = performance.now();
  for (let i = 0; i < iters; i++) {
    if (role === 0) { Atomics.store(w, 0, 2 * i + 1); Atomics.notify(w, 0, 1); waitFor(2 * i + 2); }
    else { waitFor(2 * i + 1); Atomics.store(w, 0, 2 * i + 2); Atomics.notify(w, 0, 1); }
  }
  const t1 = performance.now();
  return { scenario: spins ? `pingpong-spin${spins}` : "pingpong", nsPerRoundTrip: ((t1 - t0) * 1e6) / iters };
}
