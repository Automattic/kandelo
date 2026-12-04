/** A shadow-stack overflow is SIGSEGV, catchable on an alternate stack. */
import { describe, expect, it } from "vitest";
import { runCentralizedProgram } from "./centralized-test-helper";
import { compileSdkFixture } from "./support/compile-sdk-fixture";

describe.each(["wasm32", "wasm64"] as const)("stack overflow guard %s", (arch) => {
  it("catches overflow on an alternate stack and dies without one", async () => {
    // fork() makes the program fork-capable, so the guard is inserted by
    // fork-instrument after wasm-opt, not by the compiler's own link step.
    const program = compileSdkFixture(
      new URL("../../examples/stack_overflow_guard_test.c", import.meta.url),
      ["-pthread"],
      { forkInstrument: true, arch },
    );
    try {
      const result = await runCentralizedProgram({
        programPath: program.programPath,
        argv: ["stack_overflow_guard_test"],
        timeout: 30_000,
        useDefaultRootfs: false,
      });
      const diagnostic = `${result.stdout}\n${result.stderr}`;
      expect(result.exitCode, diagnostic).toBe(0);
      expect(result.stdout, diagnostic).toContain("PASS stack overflow catch");
      expect(result.stdout, diagnostic).toContain("PASS stack overflow catch-thread");
      expect(result.stdout, diagnostic).toContain("PASS stack overflow die");
      expect(result.stdout, diagnostic).toContain("PASS stack overflow die-thread");
      expect(result.stdout, diagnostic).toContain("PASS leaf frame, active alternate stack, and normal exit status");
      expect(result.stderr, diagnostic).toBe("");
      expect(result.hostDiagnostics, diagnostic).toEqual([]);
    } finally {
      program.cleanup();
    }
  }, 120_000);
});
