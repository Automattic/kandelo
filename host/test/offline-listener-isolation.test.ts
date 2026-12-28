import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

it.each(["none", "offline", "outbound", "published"])(
  "two guests with %s networking can listen on one port, which only published opens on the host",
  async (mode) => {
    const { stdout, stderr } = await promisify(execFile)(process.execPath, [
      "--experimental-wasm-exnref", "--import", "tsx/esm",
      fileURLToPath(new URL("./fixtures/offline-listener-run.ts", import.meta.url)),
      mode,
    ], { timeout: 30_000 });
    expect(stdout).toContain('"overlapping":true');
    expect(stdout).toContain('"exits":[0,0]');
    expect(stderr.includes("TCP listener error")).toBe(mode === "published");
    expect(stderr.includes("EADDRINUSE")).toBe(mode === "published");
  },
  40_000,
);
