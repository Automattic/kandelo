// Memory cost of N live processes on one NodeKernelHost, for the channel and
// direct paths. Samples whole-process RSS (all Worker threads share the Node
// process) with the host idle and with N processes alive and blocked, and
// reports the kernel's linear-memory high-water mark.
// Usage: KERNEL=<kernel.wasm> [ROOTFS=default] npx tsx memory.ts <sysbench.wasm> <procs> [syscalls] [hold-seconds]
import { readFileSync } from "fs";
import { resolve } from "path";
import { NodeKernelHost } from "../../host/src/node-kernel-host";

const toBuf = (b: Buffer): ArrayBuffer => b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) as ArrayBuffer;
const program = toBuf(readFileSync(resolve(process.argv[2]!)));
const procs = Number(process.argv[3] ?? 1);
const calls = Number(process.argv[4] ?? 2000);
const hold = Number(process.argv[5] ?? 4);
const kernel = process.env.KERNEL ? toBuf(readFileSync(resolve(process.env.KERNEL))) : undefined;
process.env.KANDELO_MEMORY_REPORT = "1";

const gc = (globalThis as { gc?: () => void }).gc;
const settle = async () => { for (let i = 0; i < 3; i++) { gc?.(); await new Promise((r) => setTimeout(r, 200)); } };
let ready: () => void;
const readyP = new Promise<void>((r) => { ready = r; });
let out = "";
const host = new NodeKernelHost({
  maxWorkers: procs + 8,
  ...(process.env.ROOTFS === "default" ? { rootfsImage: "default" as const } : {}),
  onStdout: (_pid, data) => { out += new TextDecoder().decode(data); if (out.includes("READY")) ready(); },
  onStderr: (_pid, data) => process.stderr.write(data),
});
await host.init(kernel);
await settle();
const idle = process.memoryUsage().rss;
const exit = host.spawn(program, ["/bin/sysbench", "hold", String(calls), String(procs), String(hold)], { env: [] });
await Promise.race([readyP, exit.then((s) => { throw new Error(`exited ${s} before READY: ${out}`); })]);
await new Promise((r) => setTimeout(r, 500));
const samples: number[] = [];
for (let i = 0; i < 5; i++) { samples.push(process.memoryUsage().rss); await new Promise((r) => setTimeout(r, 300)); }
const live = Math.max(...samples);
const status = await exit;
await host.destroy().catch(() => {});
await new Promise((r) => setTimeout(r, 500)); // let the kernel Worker's report flush
const mib = (b: number) => (b / 1048576).toFixed(1);
console.log(JSON.stringify({
  procs, status, idleRssMiB: +mib(idle), liveRssMiB: +mib(live),
  perProcessMiB: +((live - idle) / (procs + 1) / 1048576).toFixed(2),
}));
process.exit(status);
