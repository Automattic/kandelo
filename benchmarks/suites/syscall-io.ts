/**
 * Suite 4: Syscall/IO Throughput
 *
 * Measures channel IPC and I/O performance using small C benchmark programs.
 *
 * Metrics:
 *   pipe_mbps        — Write 1MB through a pipe
 *   file_write_mbps  — Write 1MB to a file
 *   file_read_mbps   — Read 1MB from a file
 *   syscall_latency_us — Average getpid round-trip over 1000 calls
 *   poll_ready_us_per_op / epoll_ready_us_per_op — A timed wait whose fd is
 *                      already ready: pays to arm and retire a deadline it
 *                      never uses
 *   poll_timeout_us_per_op / select_timeout_us_per_op — A timed wait that
 *                      runs to expiry, including the timeout itself
 *   unix_* / tcp_*   — Transfers and round trips on Unix stream sockets and
 *                      on TCP within the computer
 *   tcp_connection_us — A local connection from connect to both ends closed
 *   eventfd_*        — Writes, reads and round trips on eventfd counters
 *   poll_wait_us / epoll_wait_us / select_wait_us — A round trip whose sides
 *                      wait in that call
 *   nanosleep_100us_us / nanosleep_1ms_us — How long such a sleep takes
 *   lock_first_use_us — A process's first lock calls, one of each kind,
 *                      which include compiling the kernel's lock path
 *   lock_many_files_*_warm_us_per_op — Warmed lock operations across many
 *                      sparse files
 *   lock_dense_file_*_warm_us_per_op — Warmed lock operations across many
 *                      ranges on one file
 */
import { resolve, dirname } from "path";
import { fileURLToPath } from "url";
import { runCentralizedProgram } from "../../host/test/centralized-test-helper.js";
import type { BenchmarkSuite } from "../types.js";

import { SYSCALL_IO_PROGRAMS } from "../syscall-io-programs.js";

const __dirname = dirname(fileURLToPath(import.meta.url));
const wasmDir = resolve(__dirname, "../wasm");

function parseMetrics(stdout: string): Record<string, number> {
  const metrics: Record<string, number> = {};
  for (const line of stdout.split("\n")) {
    const match = line.match(/^(\w+)=([\d.eE+-]+)$/);
    if (match) {
      metrics[match[1]] = parseFloat(match[2]);
    }
  }
  return metrics;
}

const suite: BenchmarkSuite = {
  name: "syscall-io",

  async run(): Promise<Record<string, number>> {
    const results: Record<string, number> = {};

    for (const name of SYSCALL_IO_PROGRAMS) {
      const run = await runCentralizedProgram({
        programPath: resolve(wasmDir, `${name}.wasm`),
        argv: [name],
        timeout: 60_000,
      });
      if (run.exitCode !== 0) throw new Error(`${name} failed: ${run.stderr}`);
      Object.assign(results, parseMetrics(run.stdout));
    }

    return results;
  },
};

export default suite;
