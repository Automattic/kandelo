// Repeated memory runs (memory.ts) for channel and direct at several process
// counts, alternating order. Prints medians.
// Usage (inside scripts/dev-shell.sh): [CALLS=n] node benchmarks/in-thread-kernel/memory-table.mjs [reps] [procs...]
// CALLS (default 2000) is each process's syscall count before it blocks;
// CALLS=1 isolates structural per-process memory from transient garbage.
import { spawnSync } from "node:child_process";
import { loadavg } from "node:os";
import { writeFileSync } from "node:fs";

const OUT = ".scratch/in-thread-kernel";
const reps = Number(process.argv[2] ?? 3);
const counts = process.argv.slice(3).length ? process.argv.slice(3).map(Number) : [1, 18, 100];
const variants = {
  channel: { kernel: process.env.BASELINE_KERNEL ?? "local-binaries/source-only-v1/kernel.wasm", program: "channel" },
  direct: { kernel: process.env.DIRECT_KERNEL ?? `${OUT}/kernel-direct.wasm`, program: "direct" },
};
const median = (a) => { const s = [...a].sort((x, y) => x - y); return s[s.length >> 1]; };
const rows = {};
for (let rep = 0; rep < reps; rep++) {
  for (const n of counts) {
    const order = rep % 2 ? ["direct", "channel"] : ["channel", "direct"];
    for (const name of order) {
      const v = variants[name];
      const child = spawnSync("node", ["--expose-gc", "--import", "tsx", "benchmarks/in-thread-kernel/memory.ts",
        `${OUT}/sysbench.${v.program}.wasm`, String(n), process.env.CALLS ?? "2000", "4"], {
        env: { ...process.env, KERNEL: v.kernel, ROOTFS: "default" }, encoding: "utf8",
        timeout: 900000, maxBuffer: 1 << 26,
      });
      // The kernel Worker reports its memory on stderr.
      const text = String(child.stdout ?? "") + String(child.stderr ?? "");
      const json = text.split("\n").find((l) => l.startsWith("{"));
      const kmatch = /kernel-linear-bytes=(\d+)/.exec(text);
      const hmatch = /kernel-worker-heap-peak-bytes=(\d+)/.exec(text);
      if (!json) { process.stderr.write(`${name} n=${n}: FAILED ${text.slice(-300)}\n`); continue; }
      const r = { ...JSON.parse(json), kernelMiB: kmatch ? +(Number(kmatch[1]) / 1048576).toFixed(1) : NaN,
        heapMiB: hmatch ? +(Number(hmatch[1]) / 1048576).toFixed(1) : NaN, load: loadavg()[0] };
      ((rows[n] ??= {})[name] ??= []).push(r);
      process.stderr.write(`${rep} n=${n} ${name}: ${JSON.stringify(r)}\n`);
    }
  }
}
let md = "| Processes | Path | Idle RSS | Live RSS | Per process | Kernel memory | Kernel Worker heap peak |\n|---:|---|---:|---:|---:|---:|---:|\n";
for (const n of counts) for (const name of Object.keys(variants)) {
  const rs = rows[n]?.[name] ?? [];
  const m = (k) => rs.length ? median(rs.map((r) => r[k])) : NaN;
  md += `| ${n} | ${name} | ${m("idleRssMiB")} MiB | ${m("liveRssMiB")} MiB | ${m("perProcessMiB")} MiB | ${m("kernelMiB")} MiB | ${m("heapMiB")} MiB |\n`;
}
console.log(md);
writeFileSync(`${OUT}/memory-${Date.now()}.json`, JSON.stringify(rows, null, 1));
