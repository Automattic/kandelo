import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vitest";

const execFileAsync = promisify(execFile);
const MIB = 1024 * 1024;

describe("mmap of memory a program does not use", () => {
  it("costs the host no memory until the program touches it", async () => {
    // Vitest's own workers and memories would blur the figure, so a separate
    // process runs the machine and reports its resident memory.
    const { stdout } = await execFileAsync(
      process.execPath,
      [
        "--import",
        fileURLToPath(new URL("../node_modules/tsx/dist/loader.mjs", import.meta.url)),
        fileURLToPath(new URL("./fixtures/mmap-untouched-pages-rss.ts", import.meta.url)),
      ],
      { cwd: fileURLToPath(new URL("../..", import.meta.url)), timeout: 60_000 },
    );
    const result = JSON.parse(stdout.trim().split("\n").at(-1) ?? "") as {
      beforeBytes: number;
      mappedBytes: number;
      output: string;
      exitCode: number;
    };
    // The reused range also covers pages that were never part of the memory.
    expect(result.output).toBe("mapped overlaps=1\n");
    expect(result.exitCode).toBe(0);
    // The program maps 512 MiB. The rest is the program and its Worker.
    expect(result.mappedBytes - result.beforeBytes).toBeLessThan(256 * MIB);
  }, 90_000);
});
