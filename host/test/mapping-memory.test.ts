import { afterAll, describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

const source = new URL("./fixtures/mapping-memory.c", import.meta.url);
const programs = (["wasm32", "wasm64"] as const).map((arch) => ({ arch, ...compileSdkFixture(source, [], { arch }) }));
afterAll(() => { for (const program of programs) program.cleanup(); });

describe("the memory of a mapping", () => {
  it.each(programs)("is zero when new and kept when it moves ($arch)", async ({ programPath }) => {
    const result = await runCentralizedProgram({
      programPath, argv: ["mapping-memory", "shared"], useDefaultRootfs: false, timeout: 30_000,
    });
    expect(result.stderr).toBe("");
    expect(result.stdout).toBe("MAPPING_MEMORY_PASS\n");
    expect(result.exitCode).toBe(0);
  });
});
