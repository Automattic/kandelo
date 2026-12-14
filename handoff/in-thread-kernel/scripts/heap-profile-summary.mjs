// Summarize a V8 sampled heap profile (KANDELO_HEAP_PROFILE): bytes allocated
// per call site, optionally per syscall.
// Usage: node heap-profile-summary.mjs <profile.json> [syscalls] [top]
import { readFileSync } from "node:fs";

const [path, syscallsArg, topArg] = process.argv.slice(2);
const syscalls = Number(syscallsArg ?? 0);
const top = Number(topArg ?? 25);
const profile = JSON.parse(readFileSync(path, "utf8"));
const self = new Map();
let total = 0;
const walk = (node) => {
  const f = node.callFrame;
  const key = `${f.functionName || "(anonymous)"} ${f.url.split("/").pop()}`;
  self.set(key, (self.get(key) ?? 0) + node.selfSize);
  total += node.selfSize;
  for (const child of node.children ?? []) walk(child);
};
walk(profile.head);
const unit = (bytes) => syscalls ? `${(bytes / syscalls).toFixed(0)} B/syscall` : `${(bytes / 1048576).toFixed(1)} MiB`;
console.log(`total ${unit(total)}`);
for (const [key, bytes] of [...self].sort((a, b) => b[1] - a[1]).slice(0, top)) {
  console.log(`${unit(bytes).padStart(16)}  ${(100 * bytes / total).toFixed(1).padStart(5)}%  ${key}`);
}
