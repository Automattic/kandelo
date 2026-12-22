/**
 * Go runtime
 *
 * Measures the syscalls the Go runtime makes itself, without libc, and the
 * scheduling, locking and collection that depend on them. `go_start_ms` is
 * the wall clock of a Go program that exits at once, kernel start included.
 * docs/profiling.md lists every metric.
 */
import { resolve, dirname } from "path";
import { fileURLToPath } from "url";
import { runCentralizedProgram } from "../../host/test/centralized-test-helper.js";
import type { BenchmarkSuite } from "../types.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const programPath = resolve(__dirname, "../wasm/go-bench.wasm");

const suite: BenchmarkSuite = {
  name: "go-runtime",

  async run(): Promise<Record<string, number>> {
    const run = async (...args: string[]) => {
      const started = performance.now();
      const result = await runCentralizedProgram({
        programPath,
        argv: ["go-bench", ...args],
        useDefaultRootfs: false,
        timeout: 60_000,
      });
      if (result.exitCode !== 0) throw new Error(`go-bench failed: ${result.stderr}`);
      return { stdout: result.stdout, elapsed: performance.now() - started };
    };
    const results: Record<string, number> = { go_start_ms: (await run("start")).elapsed };
    for (const line of (await run()).stdout.split("\n")) {
      const match = line.match(/^(\w+)=([\d.eE+-]+)$/);
      if (match) results[match[1]] = parseFloat(match[2]);
    }
    return results;
  },
};

export default suite;
