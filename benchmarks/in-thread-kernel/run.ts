// Run one sysbench test on a NodeKernelHost.
// Usage: KERNEL=<kernel.wasm> [ROOTFS=default] [KANDELO_DIRECT_SYSCALLS=0] npx tsx run.ts <sysbench.wasm> <test> [n] [procs]
import { readFileSync } from "fs";
import { resolve } from "path";
import { NodeKernelHost } from "../../host/src/node-kernel-host";

const toBuf = (b: Buffer): ArrayBuffer => b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength) as ArrayBuffer;
const program = toBuf(readFileSync(resolve(process.argv[2]!)));
const kernel = process.env.KERNEL ? toBuf(readFileSync(resolve(process.env.KERNEL))) : undefined;
const host = new NodeKernelHost({
  maxWorkers: 32,
  // ROOTFS=default: the kernel serves / and /tmp from the canonical image
  // (a kernel-owned namespace, where path syscalls can run direct).
  ...(process.env.ROOTFS === "default" ? { rootfsImage: "default" as const } : {}),
  onStdout: (_pid, data) => process.stdout.write(data),
  onStderr: (_pid, data) => process.stderr.write(data),
});
await host.init(kernel);
let status = 1;
try {
  const timeoutMs = parseInt(process.env.TIMEOUT || "120000", 10);
  status = await Promise.race([
    host.spawn(program, ["/bin/sysbench", ...process.argv.slice(3)], {
      env: [],
      // STDIN_BYTES feeds that many bytes of host stdin (the `stdin` test).
      ...(process.env.STDIN_BYTES ? { stdin: new Uint8Array(Number(process.env.STDIN_BYTES)).fill(120) } : {}),
    }),
    new Promise<number>((_, reject) => setTimeout(() => reject(new Error("guest timed out")), timeoutMs)),
  ]);
} finally {
  await host.destroy().catch(() => {});
}
process.exit(status);
