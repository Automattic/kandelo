/** A shadow-stack overflow is SIGSEGV, catchable on an alternate stack. */
import { readFileSync } from "node:fs";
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

describe.each(["wasm32", "wasm64"] as const)("stack overflow guard from the SDK link %s", (arch) => {
  // Without fork() the program cannot fork, so kandelo-cc inserts the check
  // at link time. With DWARF it is a call of one checker function, which
  // keeps the DWARF's code offsets, so the DWARF stays in the program.
  it.each([
    ["an inline check", []],
    ["a checker call that keeps DWARF", ["-g", "-O0"]],
  ] as const)("catches overflow with %s", async (_form, flags) => {
    const program = compileSdkFixture(
      new URL("../../examples/stack_overflow_guard_test.c", import.meta.url),
      ["-pthread", "-DSTACK_GUARD_NO_FORK", ...flags],
      { arch },
    );
    try {
      const module = new WebAssembly.Module(readFileSync(program.programPath));
      expect(WebAssembly.Module.customSections(module, ".debug_info").length > 0).toBe(flags.length > 0);
      const result = await runCentralizedProgram({
        programPath: program.programPath,
        argv: ["stack_overflow_guard_test"],
        timeout: 30_000,
        useDefaultRootfs: false,
      });
      const diagnostic = `${result.stdout}\n${result.stderr}`;
      expect(result.exitCode, diagnostic).toBe(0);
      expect(result.stdout, diagnostic).toContain("PASS stack overflow catch\n");
      expect(result.stdout, diagnostic).toContain("PASS stack overflow catch-thread");
      expect(result.stdout, diagnostic).toContain("PASS leaf frame");
      expect(result.stderr, diagnostic).toBe("");
      expect(result.hostDiagnostics, diagnostic).toEqual([]);
    } finally {
      program.cleanup();
    }
  }, 120_000);
});
