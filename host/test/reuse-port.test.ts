/**
 * Several processes may each listen on the same TCP port with SO_REUSEPORT and
 * then divide its connections. (`one_listening` in
 * crates/runtime-core/src/ports.rs.)
 */
import { expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

it("divides a port's connections among the servers that share it", async () => {
  const fixture = compileSdkFixture(new URL("./fixtures/reuse-port.c", import.meta.url), [], { forkInstrument: true });
  try {
    const { stdout, stderr, exitCode } = await runCentralizedProgram({
      programPath: fixture.programPath,
      argv: ["reuse-port"],
      timeout: 20_000,
      useDefaultRootfs: false,
    });
    expect(stderr).toBe("");
    expect(stdout.split("\n")).toEqual([
      "without the option: Address in use",
      "SO_REUSEADDR: Address in use",
      "80 answered, 80 accepted, by 4 processes",
      "",
    ]);
    expect(exitCode).toBe(0);
  } finally {
    fixture.cleanup();
  }
}, 90_000);
