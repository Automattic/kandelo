import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { findRepoRoot, tryResolveBinary } from "../src/shared/binary-resolver";
import { FORK_RESUME_MODULE } from "../src/generated/program-extensions";
import { NodeComputer, internals } from "../src/owner/node/computer";
import { runCentralizedProgram } from "./centralized-test-helper";
import { bashForkExpected, bashForkScript } from "./fixtures/bash-fork-resume";
import { TEST_MEMORY_GROUPS, memoryGroupOfPages } from "./support/memory-group";

// The installed bash package, forking from a real shell. Its package profile
// chooses replay or on-demand resume (docs/package-management.md); the test
// holds for either and names the one it ran.
const bashBinary = tryResolveBinary("programs/bash/bash.wasm");
// A grouped launch runs the image's shared-memory variant of bash, so that
// case needs the worktree's partial image (`./run.sh partial shell bash`).
const partialDir = join(findRepoRoot(), "local-binaries/partial");
const partial = existsSync(join(partialDir, "partial.json"))
  ? JSON.parse(readFileSync(join(partialDir, "partial.json"), "utf8")) as { file: string }
  : null;
const kernelPath = tryResolveBinary("kernel.wasm");

describe.skipIf(!bashBinary)("bash forks", () => {
  const onDemand = bashBinary !== null && WebAssembly.Module.imports(
    new WebAssembly.Module(readFileSync(bashBinary)),
  ).some((entry) => entry.module === FORK_RESUME_MODULE);
  const mode = onDemand ? "on-demand" : "replay";

  it(`resumes subshells and substitutions (${mode})`, async () => {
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

  it.skipIf(partial === null || kernelPath === null)(
    `resumes them in a memory group (${mode})`,
    async () => {
      let stdout = "";
      let stderr = "";
      const host = new NodeComputer({
        onStdout: (_pid, data) => { stdout += new TextDecoder().decode(data); },
        onStderr: (_pid, data) => { stderr += new TextDecoder().decode(data); },
      }, {
        memoryGroups: TEST_MEMORY_GROUPS,
      });
      const kernel = new Uint8Array(readFileSync(kernelPath!));
      await host.start({
        from: new Uint8Array(readFileSync(join(partialDir, partial!.file))),
        kernel: kernel.buffer.slice(kernel.byteOffset, kernel.byteOffset + kernel.byteLength),
      });
      try {
        const shell = await internals(host).spawn("/bin/bash", ["bash", "-c", bashForkScript], {
          memoryGroup: memoryGroupOfPages(8192),
          stdin: new Uint8Array(),
          env: ["PATH=/bin:/usr/bin"],
        });
        expect(await shell.exit, stdout + stderr).toBe(0);
        expect(stdout.trimEnd()).toBe(bashForkExpected);
        expect(stderr).toBe("");
        // The group ended with its last member.
        await expect.poll(() => internals(host).getMemoryGroupUsage(), { timeout: 10_000 }).toEqual([]);
      } finally {
        await host.destroy();
      }
    },
    300_000,
  );
});
