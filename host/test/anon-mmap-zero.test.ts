import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

vi.setConfig({ testTimeout: 30_000 });

describe("anonymous mmap zeroing", () => {
  let fixture: ReturnType<typeof compileSdkFixture>;
  beforeAll(() => {
    fixture = compileSdkFixture(new URL("./fixtures/anon-mmap-zero.c", import.meta.url));
  }, 120_000);
  afterAll(() => fixture?.cleanup());

  it("zeroes reused pages and relies on growth for fresh pages", async () => {
    const result = await runCentralizedProgram({ programPath: fixture.programPath, timeout: 10_000 });
    expect(result.stdout).toContain("reuse ok same=1");
    // The straddling mapping must begin on the released dirty pages so the
    // test covers both the zeroed prefix and the freshly grown remainder.
    expect(result.stdout).toContain("straddle ok same=1");
    expect(result.stdout).toContain("mremap ok");
    expect(result.stdout).toContain("PASS");
    expect(result.exitCode).toBe(0);
  });
});
