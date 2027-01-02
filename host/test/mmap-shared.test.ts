import { afterAll, beforeAll, describe, it, expect, vi } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";


// This file hands each guest a 10s budget via runCentralizedProgram's
// `timeout`. Vitest's 5s default wall budget is smaller than that, so on any
// computer slower than a quiet CI runner the wall clock fires first and reports
// "Test timed out in 5000ms" instead of the guest timeout the test declared.
// Give the wall budget room to contain the guest budget; the guest timeout
// still fails the test with its own stdout/stderr diagnostics.
vi.setConfig({ testTimeout: 30_000 });

describe("MAP_SHARED mmap + msync", () => {
  let fixture: ReturnType<typeof compileSdkFixture>;
  beforeAll(() => {
    fixture = compileSdkFixture(new URL("../../programs/mmap_shared_test.c", import.meta.url));
  }, 120_000);
  afterAll(() => fixture?.cleanup());
  it("writes through MAP_SHARED mapping and flushes with msync", async () => {
    const result = await runCentralizedProgram({
      programPath: fixture.programPath,
      timeout: 10000,
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toContain("mmap ok");
    expect(result.stdout).toContain("msync ok");
    expect(result.stdout).toContain("read back: xyz");
    expect(result.stdout).toContain("read after munmap: xyzw");
    // A whole-page MAP_SHARED of a 100-byte tmpfs file must not grow it.
    expect(result.stdout).toContain("H1 no-grow ok");
    // Writeback to a kernel-owned file must survive close(fd) after mmap.
    expect(result.stdout).toContain("M2 close-survives ok");
    expect(result.stdout).toContain("mremap ok");
    expect(result.stdout).toContain("PASS");
  });
});
