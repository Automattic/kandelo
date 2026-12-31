/**
 * Suite: input delivery
 *
 * The host sends pointer moves to a program blocked reading
 * /dev/input/event1 (benchmarks/programs/input-delivery.c).
 *
 * Metrics:
 *   pointer_move_us — one move, from the host's report to the program's read,
 *                     when moves follow each other without a pause
 */
import { readFileSync } from "fs";
import { resolve, dirname } from "path";
import { fileURLToPath } from "url";
import { NodeKernelHost, internals } from "../../host/src/node-kernel-host.js";
import { INPUT_DELIVERY_ARGV, inputDeliveryRun } from "../input-delivery.js";
import type { BenchmarkSuite } from "../types.js";

const __dirname = dirname(fileURLToPath(import.meta.url));

const suite: BenchmarkSuite = {
  name: "input-delivery",

  async run(): Promise<Record<string, number>> {
    const program = new Uint8Array(readFileSync(resolve(__dirname, "../wasm/input-delivery.wasm")));
    const run = inputDeliveryRun();
    const host = new NodeKernelHost({ onStdout: (_pid, data) => run.onStdout(data) });
    try {
      await host.start({ from: "host" });
      return await run.measure((records) => internals(host).reportInput(records), host.spawn(program.buffer, INPUT_DELIVERY_ARGV).then(({ exit }) => exit));
    } finally {
      await host.destroy();
    }
  },
};

export default suite;
