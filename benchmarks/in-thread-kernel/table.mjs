// Run sysbench tests across transports with fresh hosts, alternating the
// variant order per repetition, and print medians (ns/op) with load.
// Usage (inside scripts/dev-shell.sh): node benchmarks/in-thread-kernel/table.mjs [reps]
import { execFileSync } from "node:child_process";
import { loadavg } from "node:os";
import { writeFileSync } from "node:fs";

const OUT = ".scratch/in-thread-kernel";
const stock = "local-binaries/source-only-v1/kernel.wasm";
const variants = {
  channel: { kernel: stock, program: "channel", env: {} },
  "direct-off": { kernel: `${OUT}/kernel-direct.wasm`, program: "direct", env: { KANDELO_DIRECT_SYSCALLS: "0" } },
  direct: { kernel: `${OUT}/kernel-direct.wasm`, program: "direct", env: {} },
  "spin (a)": { kernel: stock, program: "spin", env: { KANDELO_CHANNEL_SPIN_NS: "50000" } },
};
const tests = (process.env.TESTS ?? "getpid:20000,getppid:20000,clock:20000,stat:5000,fstat:20000,open-read-close:2000,pipe-pingpong:2000,create-files:1000,fork-exit:20,fork-exec:10")
  .split(",").map((t) => t.split(":"));
const reps = Number(process.argv[2] ?? 3);
const median = (a) => { const s = [...a].sort((x, y) => x - y); return s[s.length >> 1]; };
const results = {};
const loads = [];
for (let rep = 0; rep < reps; rep++) {
  const order = Object.keys(variants);
  if (rep % 2) order.reverse();
  for (const [test, n] of tests) {
    for (const name of order) {
      const v = variants[name];
      loads.push(loadavg()[0]);
      let out = "";
      try {
        out = execFileSync("npx", ["tsx", "benchmarks/in-thread-kernel/run.ts", `${OUT}/sysbench.${v.program}.wasm`, test, n], {
          env: { ...process.env, KERNEL: v.kernel, ROOTFS: "default", TIMEOUT: "300000", ...v.env },
          encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], timeout: 360000,
        });
      } catch (e) { out = String(e.stdout ?? ""); }
      const rounds = out.split("\n").map((l) => l.split(" ")).filter((p) => p[0] === test).map((p) => Number(p[1]));
      (results[test] ??= {})[name] ??= [];
      if (rounds.length) results[test][name].push(median(rounds));
      process.stderr.write(`${rep} ${test} ${name}: ${rounds.length ? median(rounds).toFixed(1) : "FAILED"}\n`);
    }
  }
}
const names = Object.keys(variants);
let md = `| Test | ${names.join(" | ")} | channel ÷ direct |\n|---|${names.map(() => "---:").join("|")}|---:|\n`;
for (const [test] of tests) {
  const cell = (name) => results[test]?.[name]?.length ? median(results[test][name]) : NaN;
  const fmt = (ns) => Number.isNaN(ns) ? "failed" : ns >= 1e6 ? `${(ns / 1e6).toFixed(2)} ms` : ns >= 1e3 ? `${(ns / 1e3).toFixed(1)} µs` : `${ns.toFixed(0)} ns`;
  md += `| ${test} | ${names.map((n) => fmt(cell(n))).join(" | ")} | ${(cell("channel") / cell("direct")).toFixed(1)}× |\n`;
}
md += `\nOne-minute load during the runs: ${Math.min(...loads).toFixed(1)}–${Math.max(...loads).toFixed(1)}. ${reps} repetitions, median of per-run medians.\n`;
console.log(md);
writeFileSync(`${OUT}/table-${Date.now()}.json`, JSON.stringify({ results, loads }, null, 1));
