import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vitest";

const execFileAsync = promisify(execFile);
const MIB = 1024 * 1024;
const WAVE_CHILDREN = 8;
const WAVE_COUNT = 32;
const harnessPath = fileURLToPath(
  new URL("./fixtures/process-memory-reclamation-rss.ts", import.meta.url),
);
const tsxLoaderPath = fileURLToPath(
  new URL("../node_modules/tsx/dist/loader.mjs", import.meta.url),
);

type HarnessResult = {
  childMiB: number;
  pressureBytes: number;
  samples: Array<{
    completedChildren: number;
    rssBytes: number;
  }>;
  slopeBytesPerChild: number;
  slopeMiBPerChild: number;
  lateGrowthBytes: number;
  lateGrowthMiB: number;
  stderr: string[];
  diagnostics: string[];
};

/** Run the churn in a process of its own and return what it measured. */
async function runChurn(options: {
  waves: number;
  waveChildren: number;
  childMiB: number;
}): Promise<HarnessResult> {
  const { stdout, stderr } = await execFileAsync(
    process.execPath,
    ["--import", tsxLoaderPath, harnessPath],
    {
      cwd: fileURLToPath(new URL("../..", import.meta.url)),
      env: {
        ...process.env,
        KANDELO_RECLAIM_WARMUP_CHILDREN: "4",
        KANDELO_RECLAIM_WAVE_CHILDREN: String(options.waveChildren),
        KANDELO_RECLAIM_WAVES: String(options.waves),
        KANDELO_RECLAIM_CHILD_MIB: String(options.childMiB),
        KANDELO_RECLAIM_PRESSURE_BYTES: String(4 * MIB),
      },
      maxBuffer: 8 * MIB,
      timeout: 180_000,
    },
  );
  // Same allowance as ordinary-process-exit.test.ts: locally built
  // fixtures are unstamped, and the worker's documented
  // kandelo.abi.contract warning is not a reclamation diagnostic.
  const unexpectedStderr = stderr
    .split("\n")
    .filter((line) => !line.includes("lacks a kandelo.abi.contract stamp"))
    .join("\n");
  expect(unexpectedStderr).toBe("");

  const lines = stdout.trim().split("\n");
  return JSON.parse(lines.at(-1) ?? "") as HarnessResult;
}

describe("process-memory reclamation under real sequential spawn churn", () => {
  it(
    "makes exact-fenced retired memories collectible under bounded pressure",
    async () => {
      // WHY: Vitest itself owns workers and shared memories, so RSS measured
      // inside its process is not attributable to this lifecycle. The
      // allocator's fixed, bounded ordinary ArrayBuffer pressure is collection
      // evidence, not an engine API or a scheduling promise.
      const result = await runChurn({
        waves: WAVE_COUNT,
        waveChildren: WAVE_CHILDREN,
        childMiB: 8,
      });
      expect(result.stderr).toEqual([]);
      expect(result.diagnostics).toEqual([]);
      expect(result.samples.map((sample) => sample.completedChildren)).toEqual(
        Array.from({ length: WAVE_COUNT + 1 }, (_, wave) => wave * WAVE_CHILDREN),
      );
      expect(result.pressureBytes).toBe(4 * MIB);

      // A stale listener, Worker, lease, or process-table reference would keep
      // the retired Memory live even when ordinary allocation pressure makes
      // the engine collect. Permit noise, but reject history-proportional
      // retention. WHY: 48 children can end during startup/collection growth:
      // the same process failed that short window, then leveled off at 256.
      // Keep one persistent host and the original limits; restarting or
      // forcing GC would hide the history this test must observe. See
      // docs/measurements/2026-10-20-process-memory-rss-window.md.
      expect(
        result.slopeBytesPerChild,
        JSON.stringify(result),
      ).toBeLessThanOrEqual(2 * MIB);
      expect(
        result.lateGrowthBytes,
        JSON.stringify(result),
      ).toBeLessThanOrEqual(64 * MIB);
    },
    200_000,
  );

  it(
    "does not keep several large ended processes in memory",
    async () => {
      const result = await runChurn({ waves: 6, waveChildren: 8, childMiB: 64 });
      expect(result.stderr).toEqual([]);
      expect(result.diagnostics).toEqual([]);
      // One child is live at a time. V8 left to itself kept about 16 ended
      // ones, and the peak was 1.5 to 2.4 GB. Collecting every 256 MiB of
      // ended memory kept it below 0.7 GB. See
      // docs/measurements/2026-12-25-process-memory-collection.md.
      const peak = Math.max(...result.samples.map((sample) => sample.rssBytes));
      expect(peak, JSON.stringify(result)).toBeLessThan(1024 * MIB);
    },
    200_000,
  );
});
