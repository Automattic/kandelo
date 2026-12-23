import { expect, it } from "vitest";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { runCentralizedProgram } from "./centralized-test-helper";

it("reports CPU time and process sizes through procfs", async () => {
  const { programPath, cleanup } = compileSdkFixture(
    new URL("./fixtures/procfs-cpu-time.c", import.meta.url), [], { forkInstrument: true },
  );
  try {
    const result = await runCentralizedProgram({
      programPath, argv: ["procfs-cpu-time"], timeout: 30_000,
      useDefaultRootfs: false,
    });
    expect(result.exitCode, `${result.stdout}\n${result.stderr}`).toBe(0);
    expect(result.stdout).toContain("PROCFS_CPU_TIME_PASS");
  } finally { cleanup(); }
}, 120_000);
