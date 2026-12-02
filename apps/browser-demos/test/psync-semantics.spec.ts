import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { checkPsyncSemantics } from "../../../host/test/fixtures/psync-semantics";
import { PSYNC_GUEST_PATH, PSYNC_REJECTED, PSYNC_UNDECLARED_PATH, psyncTestImage } from "../../../host/test/fixtures/psync-test-image";

const repository = resolve(import.meta.dirname, "../../..");
let directory: string;

test.beforeAll(async () => {
  test.setTimeout(120_000);
  directory = mkdtempSync(join(repository, ".scratch/psync-browser-"));
  writeFileSync(join(directory, "rootfs.vfs"), await psyncTestImage());
  writeFileSync(join(directory, "kernel.wasm"), readFileSync(resolveBinary("kernel.wasm")));
  writeFileSync(join(directory, "index.html"), "<!doctype html><title>Process-shared synchronization tests</title>");
});

test.afterAll(() => {
  if (directory) rmSync(directory, { recursive: true, force: true });
});

for (const executionBackend of ["ordinary", "memory-group"] as const) {
  test(`process-shared synchronization in the ${executionBackend} backend`, async ({ page, browserName }, info) => {
    const grouped = executionBackend === "memory-group";
    test.skip(grouped && browserName === "webkit", "Shared-memory groups are supported on Chromium and Firefox");
    test.setTimeout(300_000);
    const pageErrors: string[] = [];
    page.on("pageerror", error => pageErrors.push(error.message));
    await page.goto(`/@fs${directory}/index.html`);
    const result = await page.evaluate(async ({ repository, directory, executionBackend, program, undeclared, rejected }) => {
      const { BrowserKernel } = await import(`/@fs${repository}/host/src/browser-kernel-host.ts`);
      const { describeWasmArtifactPolicyFailures } = await import(`/@fs${repository}/host/src/constants.ts`);
      const [kernelWasm, vfsImage] = await Promise.all(["kernel.wasm", "rootfs.vfs"].map(async asset => {
        const response = await fetch(`/@fs${directory}/${asset}`);
        if (!response.ok) throw Error(`Could not load ${asset}: ${response.status}`);
        return response.arrayBuffer();
      }));
      const grouped = executionBackend === "memory-group";
      let stdout = "", stderr = "";
      const diagnostics: unknown[] = [];
      const decoder = new TextDecoder();
      const host = new BrowserKernel({
        maxMemoryPages: 1024, kernelMaxPages: 1024,
        ...(grouped ? {
          experimentalMemoryGroup: { maximumPages: 2048, maximumProcesses: 8, maximumTasks: 16 },
        } : {}),
        onStdout: (bytes: Uint8Array) => { stdout += decoder.decode(bytes); },
        onStderr: (bytes: Uint8Array) => { stderr += decoder.decode(bytes); },
        onHostDiagnostic: (event: unknown) => diagnostics.push(event),
      });
      try {
        await host.initFromOwnedImage({ kernelWasm, vfsImage });
        for (const { path, reason } of rejected) {
          const bytes = await host.readFileFromVfs(path);
          if (!bytes || !describeWasmArtifactPolicyFailures(Uint8Array.from(bytes).buffer).join("\n").includes(reason)) {
            throw Error(`Expected ${reason} for ${path}`);
          }
          try {
            await host.spawnFromVfs(path, [path]);
          } catch (error) {
            if (/errno 8|program extension|function signature/.test(String(error))) continue;
            throw error;
          }
          throw Error(`Host admitted invalid psync artifact ${path}`);
        }
        const probe = await host.spawnFromVfs(undeclared, [undeclared]);
        const undeclaredExit = await probe.exit;
        const guest = await host.spawnFromVfs(program, [program, ...(grouped ? ["semaphores"] : [])], {
          executionBackend,
        });
        const exitCode = await guest.exit;
        const group = grouped ? await host.getMemoryGroupUsage() : null;
        return { exitCode, undeclaredExit, stdout, stderr, diagnostics, group };
      } finally { await host.destroy(); }
    }, { repository, directory, executionBackend, program: PSYNC_GUEST_PATH, undeclared: PSYNC_UNDECLARED_PATH, rejected: PSYNC_REJECTED });

    writeFileSync(info.outputPath("result.json"), JSON.stringify(result, null, 2) + "\n");
    expect(result.undeclaredExit).toBe(0);
    expect(result.exitCode, result.stdout + result.stderr).toBe(0);
    expect(checkPsyncSemantics(result.stdout, grouped ? "sem-" : ""), result.stdout).toEqual([]);
    expect(result.stderr).toBe("");
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    if (grouped) expect(result.group?.admission.tasks).toBe(0);
  });
}
