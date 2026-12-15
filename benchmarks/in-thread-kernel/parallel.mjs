// Lock contention: P processes run a sysbench test at once (each in its own
// Worker), for channel and direct. Prints per-process ns/op medians.
// Usage (inside scripts/dev-shell.sh): node benchmarks/in-thread-kernel/parallel.mjs [test] [n] [procs...]
import { execFileSync } from "node:child_process";
import { loadavg } from "node:os";

const OUT = ".scratch/in-thread-kernel";
const test = process.argv[2] ?? "stat";
const n = process.argv[3] ?? "5000";
const procs = process.argv.slice(4).length ? process.argv.slice(4) : ["1", "2", "4", "8", "14", "18"];
const variants = {
  channel: { kernel: "local-binaries/source-only-v1/kernel.wasm", program: "channel" },
  direct: { kernel: `${OUT}/kernel-direct.wasm`, program: "direct" },
};
const median = (a) => { const s = [...a].sort((x, y) => x - y); return s[s.length >> 1]; };
console.log(`| Processes | ${Object.keys(variants).join(" | ")} | load |\n|---:|${Object.keys(variants).map(() => "---:").join("|")}|---:|`);
for (const p of procs) {
  const cells = [];
  const load = loadavg()[0];
  for (const [name, v] of Object.entries(variants)) {
    let out = "";
    try {
      out = execFileSync("npx", ["tsx", "benchmarks/in-thread-kernel/run.ts", `${OUT}/sysbench.${v.program}.wasm`, test, n, p], {
        env: { ...process.env, KERNEL: v.kernel, ROOTFS: "default", TIMEOUT: "600000" },
        encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], timeout: 660000,
      });
    } catch (e) { out = String(e.stdout ?? ""); }
    const values = out.split("\n").map((l) => l.split(" ")).filter((f) => f[0]?.startsWith(test)).map((f) => Number(f[1]));
    const per = p === "1" ? values.slice(1) : values; // single-process mode prints rounds
    const ns = per.length ? median(per) : NaN;
    cells.push(Number.isNaN(ns) ? "failed" : ns >= 1000 ? `${(ns / 1000).toFixed(1)} µs` : `${ns.toFixed(0)} ns`);
    process.stderr.write(`${test} procs=${p} ${name}: ${per.map((x) => x.toFixed(0)).join(" ")}\n`);
  }
  console.log(`| ${p} | ${cells.join(" | ")} | ${load.toFixed(1)} |`);
}
