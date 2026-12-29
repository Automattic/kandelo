/**
 * An exception that leaves a caught signal handler retires the handler
 * frame before it unwinds further: libc and kernel handler depth, the
 * kernel's alternate-stack use, and the shadow-stack window. The blocked
 * mask stays the handler's mask, as on Linux, where such an exit skips
 * rt_sigreturn. Without the retirement, an SA_ONSTACK handler's exception
 * left the window on the alternate stack and the catching frame died of a
 * false stack overflow (SIGSEGV).
 *
 * `programs/signal_handler_exception.cpp` is built by
 * scripts/build-programs.sh as a fork-instrumented wasm32 program and as a
 * raw wasm64 fixture; the trampoline in libc/glue has both encodings.
 */
import { describe, expect, it } from "vitest";
import { join } from "node:path";
import { findRepoRoot, resolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

const wasm32Program = resolveBinary("programs/signal_handler_exception.wasm");
const wasm64Program = join(
  findRepoRoot(),
  "local-binaries/test-fixtures/wasm64/signal_handler_exception.raw.wasm",
);
const TERMINATED_BY_SIGABRT = 128 + 6;
const modes = ["regular", "alternate", "nested", "overflow"] as const;

async function run(programPath: string, mode: string) {
  return runCentralizedProgram({
    programPath,
    argv: ["signal_handler_exception", mode],
    timeout: 30_000,
    useDefaultRootfs: false,
  });
}

describe.each([
  ["wasm32", wasm32Program],
  ["wasm64", wasm64Program],
] as const)("exception leaving a signal handler (%s)", (_arch, programPath) => {
  it.each(modes)("retires the handler frame: %s", async (mode) => {
    const result = await run(programPath, mode);
    const diagnostic = `${result.stdout}\n${result.stderr}`;
    expect(result.exitCode, diagnostic).toBe(0);
    expect(result.stdout, diagnostic).toContain(`PASS ${mode}`);
    expect(result.stderr, diagnostic).toBe("");
    expect(result.hostDiagnostics, diagnostic).toEqual([]);
  }, 60_000);

  it("terminates through std::terminate when nothing catches it", async () => {
    const result = await run(programPath, "uncaught");
    expect(result.exitCode, result.stdout + result.stderr).toBe(TERMINATED_BY_SIGABRT);
    expect(result.stderr).toContain("libc++abi: terminating");
  }, 60_000);
});

describe("exception leaving a forking signal handler", () => {
  it("retires the frame in the fork-instrumented parent and child", async () => {
    const result = await run(wasm32Program, "fork");
    const diagnostic = `${result.stdout}\n${result.stderr}`;
    expect(result.exitCode, diagnostic).toBe(0);
    expect(result.stdout, diagnostic).toContain("PASS fork");
    expect(result.stderr, diagnostic).toBe("");
  }, 60_000);
});
