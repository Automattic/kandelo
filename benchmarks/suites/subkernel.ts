/**
 * Suite: Experimental subkernel (Node only)
 *
 * Runs the same program through the channel path and through the
 * experimental `kandelo.syscall.v1` subkernel entry.
 *
 * Metrics, each as channel_<case>_ns and subkernel_<case>_ns:
 *   getpid, write_devnull — one call
 *   pipe_write_read_pair  — a 16-byte write and read on one pipe
 *   sem_post_wait_pair    — an uncontended process-shared semaphore post+wait
 *   sem_pingpong_roundtrip — two processes alternating on two semaphores
 */
import { resolve, dirname } from "path";
import { fileURLToPath } from "url";
import { runCentralizedProgram } from "../../host/test/centralized-test-helper.js";
import type { BenchmarkSuite } from "../types.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const programPath = resolve(dirname(__dirname), "wasm/subkernel-latency.wasm");

function parseMetrics(stdout: string): Record<string, number> {
  const metrics: Record<string, number> = {};
  for (const line of stdout.split("\n")) {
    const match = line.match(/^(\w+)=([\d.eE+-]+)$/);
    if (match) metrics[match[1]] = parseFloat(match[2]);
  }
  return metrics;
}

async function measure(mode: "libc" | "direct"): Promise<Record<string, number>> {
  const result = await runCentralizedProgram({
    programPath,
    argv: ["subkernel-latency", mode],
    timeout: 120_000,
    experimentalSubkernel: mode === "direct",
  });
  if (result.exitCode !== 0) throw new Error(`subkernel-latency ${mode} failed: ${result.stderr}`);
  const { direct_calls: direct, channel_calls: channel, ...metrics } = parseMetrics(result.stdout);
  if (mode === "direct" && (direct === 0 || channel !== 0)) {
    throw new Error(`subkernel-latency direct used the channel path: direct=${direct} channel=${channel}`);
  }
  return metrics;
}

const suite: BenchmarkSuite = {
  name: "subkernel",

  async run(): Promise<Record<string, number>> {
    const results: Record<string, number> = {};
    for (const [prefix, mode] of [["channel", "libc"], ["subkernel", "direct"]] as const) {
      for (const [name, value] of Object.entries(await measure(mode))) {
        results[`${prefix}_${name}`] = value;
      }
    }
    return results;
  },
};

export default suite;
