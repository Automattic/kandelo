import { expect, it } from "vitest";
import { compileSdkFixture } from "./support/compile-sdk-fixture";
import { runCentralizedProgram } from "./centralized-test-helper";

it("signals the foreground group for control characters a guest writes to a PTY master", async () => {
  const { programPath, cleanup } = compileSdkFixture(
    new URL("./fixtures/pty-master-signals.c", import.meta.url), [], { forkInstrument: true },
  );
  try {
    const result = await runCentralizedProgram({
      programPath, argv: ["pty-master-signals"], timeout: 30_000,
      useDefaultRootfs: false,
    });
    expect(result.exitCode, `${result.stdout}\n${result.stderr}`).toBe(0);
    expect(result.stdout).toContain("PTY_MASTER_SIGNALS_PASS");
  } finally { cleanup(); }
}, 120_000);
