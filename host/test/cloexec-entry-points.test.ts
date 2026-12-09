import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

vi.setConfig({ testTimeout: 30_000 });

describe("libc close-on-exec entry points", () => {
  let fixture: ReturnType<typeof compileSdkFixture>;
  beforeAll(() => {
    fixture = compileSdkFixture(new URL("./fixtures/cloexec-entry-points.c", import.meta.url));
  }, 120_000);
  afterAll(() => fixture?.cleanup());

  it("sets FD_CLOEXEC exactly when the caller asks for it", async () => {
    const result = await runCentralizedProgram({ programPath: fixture.programPath, timeout: 10_000 });
    for (const name of ["open", "open O_CLOEXEC", "fopen re", "fopen r", "fdopen re", "F_DUPFD_CLOEXEC", "F_DUPFD"]) {
      expect(result.stdout).toContain(`${name} ok`);
    }
    expect(result.stdout).toContain("PASS");
    expect(result.exitCode).toBe(0);
  });
});
