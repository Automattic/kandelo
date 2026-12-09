import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

vi.setConfig({ testTimeout: 60_000 });

// libc keeps a few mappings that malloc frees and hands them back for the
// next request of the same size (libc/musl-overlay/src/malloc/mallocng/
// kandelo_retain.c). A reused mapping must still behave like a fresh one.
describe("libc malloc mapping retention", () => {
  let fixture: ReturnType<typeof compileSdkFixture>;
  beforeAll(() => {
    fixture = compileSdkFixture(new URL("./fixtures/malloc-retention.c", import.meta.url), ["-lpthread"],
      { forkInstrument: true });
  }, 120_000);
  afterAll(() => fixture?.cleanup());

  it("returns zeroed memory and keeps the heap coherent across threads and fork", async () => {
    const result = await runCentralizedProgram({ programPath: fixture.programPath, timeout: 50_000 });
    for (const name of ["calloc", "realloc", "threads", "fork"]) {
      expect(result.stdout).toContain(`${name} ok`);
    }
    expect(result.stdout).toContain("PASS");
    expect(result.exitCode).toBe(0);
  });
});
