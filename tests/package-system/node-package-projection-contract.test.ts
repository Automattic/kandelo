import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { describe, expect, it } from "vitest";

const repoRoot = resolve(import.meta.dirname, "../..");

describe("@kandelo/node package preparation contract", () => {
  it("runs the checked preparation script on every npm pack", () => {
    const packageJson = JSON.parse(
      readFileSync(join(repoRoot, "host", "node", "package.json"), "utf8"),
    ) as { scripts?: Record<string, string> };

    expect(packageJson.scripts?.prepack).toContain(
      "bash ../../scripts/prepare-node-package.sh",
    );
  });
});
