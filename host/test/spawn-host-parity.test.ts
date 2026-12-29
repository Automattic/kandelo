/** What both hosts have to pass on for programs to start as configured. How
 * programs start is shared code; see program-launcher.test.ts. */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const nodeEntry = join(repoRoot, "host", "node", "src", "node-kernel-worker-entry.ts");
const browserEntry = join(repoRoot, "host", "web", "src", "browser-kernel-worker-entry.ts");

describe("spawn host parity", () => {
  it("both hosts copy a forked memory in the configured mode", () => {
    for (const entry of [nodeEntry, browserEntry]) {
      const source = readFileSync(entry, "utf8");
      expect(source, entry).toMatch(/programs\.openMemories\(\{[\s\S]*?forkCopy(?:: msg\.config\.forkCopy)?,[\s\S]*?\}\);/);
      expect(source, entry).toContain("msg.config.forkCopy");
    }
    for (const host of ["node/src/node-kernel-host.ts", "web/src/browser-kernel-host.ts"]) {
      expect(
        readFileSync(join(repoRoot, "host", host), "utf8"),
        host,
      ).toContain("forkCopy: this.options.forkCopy,");
    }
  });
});
