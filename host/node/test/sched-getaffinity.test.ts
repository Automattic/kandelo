import { availableParallelism } from "node:os";
import { describe, expect, it } from "vitest";
import { resolveBinary } from "../src/binary-resolver";
import { runCentralizedProgram } from "../../test/centralized-test-helper";

describe("sched_getaffinity", () => {
  it.each([
    ["wasm32", "programs/sched-getaffinity.wasm"],
    ["wasm64", "programs/wasm64/sched-getaffinity.wasm"],
  ])(
    "preserves Linux raw and libc semantics for %s",
    async (_arch, path) => {
      const result = await runCentralizedProgram({
        programPath: resolveBinary(path),
        argv: ["sched-getaffinity", "1"],
        cpuCount: 1,
        timeout: 10_000,
        useDefaultRootfs: false,
      });

      expect(result.exitCode).toBe(0);
      expect(result.stdout).toBe("sched-getaffinity-ok raw=4 cpus=1\n");
      expect(result.stderr).toBe("");
    },
    30_000,
  );

  // The host's processor count reaches sysconf and the affinity mask, up to
  // the 32 processors the four-byte raw mask can name.
  it.each([
    [3, 3],
    [32, 32],
    [40, 32],
  ])(
    "reports a host count of %i as %i processors",
    async (cpuCount, reported) => {
      const result = await runCentralizedProgram({
        programPath: resolveBinary("programs/sched-getaffinity.wasm"),
        argv: ["sched-getaffinity", String(reported)],
        cpuCount,
        timeout: 10_000,
        useDefaultRootfs: false,
      });

      expect(result.stderr).toBe("");
      expect(result.stdout).toBe(`sched-getaffinity-ok raw=4 cpus=${reported}\n`);
      expect(result.exitCode).toBe(0);
    },
    30_000,
  );

  it("reports the Node process's available parallelism by default", async () => {
    const reported = Math.min(availableParallelism(), 32);
    const result = await runCentralizedProgram({
      programPath: resolveBinary("programs/sched-getaffinity.wasm"),
      argv: ["sched-getaffinity", String(reported)],
      timeout: 10_000,
      useDefaultRootfs: false,
    });

    expect(result.stderr).toBe("");
    expect(result.stdout).toBe(`sched-getaffinity-ok raw=4 cpus=${reported}\n`);
    expect(result.exitCode).toBe(0);
  }, 30_000);
});
