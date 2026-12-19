import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { tryResolveBinary } from "../src/binary-resolver";
import { FORK_RESUME_MODULE } from "../src/generated/program-extensions";
import { runCentralizedProgram } from "./centralized-test-helper";
import { bashForkExpected, bashForkScript } from "./fixtures/bash-fork-resume";

// The installed bash package, forking from a real shell. Its package profile
// chooses replay or on-demand resume (docs/package-management.md); the test
// holds for either and names the one it ran.
const bashBinary = tryResolveBinary("programs/bash/bash.wasm");

describe.skipIf(!bashBinary)("bash forks", () => {
  const onDemand = bashBinary !== null && WebAssembly.Module.imports(
    new WebAssembly.Module(readFileSync(bashBinary)),
  ).some((entry) => entry.module === FORK_RESUME_MODULE);

  it(`resumes subshells and substitutions (${onDemand ? "on-demand" : "replay"})`, async () => {
    const result = await runCentralizedProgram({
      programPath: bashBinary!,
      argv: ["bash", "-c", bashForkScript],
      timeout: 120_000,
      captureForkCount: true,
    });
    expect(result.exitCode, result.stdout + result.stderr).toBe(0);
    expect(result.stdout.trimEnd()).toBe(bashForkExpected);
    expect(result.stderr).toBe("");
    // The top-level shell forks forty subshells and forty substitutions in
    // the loops alone; each sample is its fork count when a child appeared.
    const forks = Math.max(...(result.forkCountSamples ?? []).map(Number));
    expect(forks).toBeGreaterThanOrEqual(80);
  }, 180_000);
});
