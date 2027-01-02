/** What both hosts have to pass on for programs to start as configured. How
 * programs start is shared code; see program-launcher.test.ts. */
import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

describe("spawn host parity", () => {
  it("both hosts copy a forked memory in the configured mode", () => {
    const start = readFileSync(join(repoRoot, "host", "src", "kernel/start-computer.ts"), "utf8");
    expect(start).toMatch(/programs\.openMemories\(\{[\s\S]*?forkCopy: config\.forkCopy,[\s\S]*?\}\);/);
    expect(readFileSync(join(repoRoot, "host", "src", "owner/computer-internals.ts"), "utf8")).toContain("forkCopy: options.forkCopy,");
  });
});
