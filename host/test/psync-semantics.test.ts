/**
 * POSIX process-shared synchronization, case by case, on Node.
 *
 * `examples/psync_semantics_test.c` runs each case in its own process under a
 * deadline and reports PASS or DIVERGE. The expected result of every case is
 * recorded in `fixtures/psync-semantics.ts`, so known gaps stay visible and
 * each fix must flip its entry. The Chromium spec checks the same table.
 */
import { describe, expect, it } from "vitest";
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { runCentralizedProgram } from "./centralized-test-helper";
import { NodeKernelHost } from "../src/node-kernel-host";
import { describeWasmArtifactPolicyFailures } from "../src/constants";
import { checkPsyncSemantics } from "./fixtures/psync-semantics";
import { PSYNC_GUEST_PATH, PSYNC_REJECTED, PSYNC_UNDECLARED_PATH, psyncTestImage } from "./fixtures/psync-test-image";

const __dirname = dirname(fileURLToPath(import.meta.url));
const programPath = join(__dirname, "../../examples/psync_semantics_test.wasm");

describe("process-shared synchronization", () => {
  it("matches the recorded result of every case", async () => {
    // A supported fixture must be built, not skipped.
    expect(existsSync(programPath), `${programPath}: run scripts/build-programs.sh`).toBe(true);
    const result = await runCentralizedProgram({
      programPath,
      argv: ["psync_semantics_test"],
      timeout: 240_000,
      useDefaultRootfs: false,
    });
    expect(result.exitCode, result.stdout + result.stderr).toBe(0);
    expect(checkPsyncSemantics(result.stdout), result.stdout).toEqual([]);
  }, 300_000);

  it("runs the same semaphore cases in a shared-memory group", async () => {
    let stdout = "", stderr = "";
    const decoder = new TextDecoder();
    const host = new NodeKernelHost({
      rootfsImage: await psyncTestImage(),
      maxPages: 2048,
      kernelMaxPages: 1024,
      experimentalMemoryGroup: { maximumPages: 2048, maximumProcesses: 8, maximumTasks: 16 },
      onStdout: (_pid, bytes) => { stdout += decoder.decode(bytes); },
      onStderr: (_pid, bytes) => { stderr += decoder.decode(bytes); },
    });
    try {
      await host.init();
      for (const { path, reason } of PSYNC_REJECTED) {
        const bytes = await host.readFileFromVfs(path);
        expect(bytes).toBeTruthy();
        expect(describeWasmArtifactPolicyFailures(Uint8Array.from(bytes!).buffer).join("\n")).toContain(reason);
        await expect(host.spawnFromVfs(path, [path])).rejects.toThrow(/errno 8|program extension|function signature/);
      }
      const undeclared = await host.spawnFromVfs(PSYNC_UNDECLARED_PATH, [PSYNC_UNDECLARED_PATH]);
      expect(await undeclared.exit).toBe(0);
      const guest = await host.spawnFromVfs(PSYNC_GUEST_PATH, [PSYNC_GUEST_PATH, "semaphores"], {
        executionBackend: "memory-group",
      });
      expect(await guest.exit, stdout + stderr).toBe(0);
      expect(checkPsyncSemantics(stdout, "sem-"), stdout).toEqual([]);
      expect(stderr).toBe("");
      expect((await host.getMemoryGroupUsage())?.admission.tasks).toBe(0);
    } finally { await host.destroy(); }
  }, 150_000);
});
