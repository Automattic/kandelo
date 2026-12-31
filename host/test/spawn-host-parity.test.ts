/** What both hosts have to pass on for programs to start as configured. How
 * programs start is shared code; see program-launcher.test.ts. */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const nodeEntry = join(repoRoot, "host", "src", "node-kernel-worker-entry.ts");
const browserEntry = join(repoRoot, "host", "src", "browser-kernel-worker-entry.ts");

describe("spawn host parity", () => {
  it("both hosts copy a forked memory in the configured mode", () => {
    const start = readFileSync(join(repoRoot, "host", "src", "start-computer.ts"), "utf8");
    expect(start).toMatch(/programs\.openMemories\(\{[\s\S]*?forkCopy: config\.forkCopy,[\s\S]*?\}\);/);
    for (const entry of [nodeEntry, browserEntry]) expect(readFileSync(entry, "utf8"), entry).toContain("await startComputer(msg, runtime, {");
    for (const host of ["node-kernel-host.ts", "browser-kernel-host.ts"]) {
      expect(
        readFileSync(join(repoRoot, "host", "src", host), "utf8"),
        host,
      ).toContain("forkCopy: options.forkCopy,");
    }
  });
});
