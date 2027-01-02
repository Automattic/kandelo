import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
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

for (const backend of ["ordinary", "memory-group"] as const) {
  test(`process-shared synchronization in the ${backend} backend`, async ({ page, browserName }, info) => {
    const grouped = backend === "memory-group";
    test.skip(grouped && browserName === "webkit", "Grouped WebKit is experimental and outside this test matrix");
    test.setTimeout(300_000);
    const pageErrors: string[] = [];
    page.on("pageerror", error => pageErrors.push(error.message));
    await page.goto(`/@fs${directory}/index.html`);
    const result = await page.evaluate(async ({ repository, directory, backend, program, undeclared, rejected }) => {
      const { BrowserComputer, internals } = await import(`/@fs${repository}/host/src/owner/browser/computer.ts`);
      const [kernelWasm, vfsImage] = await Promise.all(["kernel.wasm", "rootfs.vfs"].map(async asset => {
        const response = await fetch(`/@fs${directory}/${asset}`);
        if (!response.ok) throw Error(`Could not load ${asset}: ${response.status}`);
        return response.arrayBuffer();
      }));
      const grouped = backend === "memory-group";
      let stdout = "", stderr = "";
      const diagnostics: unknown[] = [];
      const decoder = new TextDecoder();
      const host = new BrowserComputer({
        maxProgramMemoryBytes: 64 * 1024 * 1024,
        onStdout: (_pid: number, bytes: Uint8Array) => { stdout += decoder.decode(bytes); },
        onStderr: (_pid: number, bytes: Uint8Array) => { stderr += decoder.decode(bytes); },
        onHostDiagnostic: (event: unknown) => diagnostics.push(event),
      }, {
        kernelMaxPages: 1024,
      });
      try {
        await internals(host).start({ from: vfsImage, kernel: kernelWasm, transferImage: true });
        for (const { path, reason } of rejected) {
          try {
            await host.spawn(path, [path]);
          } catch (error) {
            if (String(error).includes(reason)) continue;
            throw error;
          }
          throw Error(`Host admitted invalid psync artifact ${path}`);
        }
        const probe = await host.spawn(undeclared, [undeclared]);
        const undeclaredExit = await probe.exit;
        const guest = await internals(host).spawn(program, [program], grouped ? {
          memoryGroup: { create: { memoryBytes: 2048 * 65536, maximumProcesses: 8, maximumTasks: 16 } },
        } : {});
        const exitCode = await guest.exit;
        // The group ends with its last member; its retirement follows the
        // exit, so wait for the computer to list no group.
        let groups = await internals(host).getMemoryGroupUsage();
        for (const deadline = Date.now() + 10_000; groups.length > 0 && Date.now() < deadline;) {
          await new Promise(resolve => setTimeout(resolve, 20));
          groups = await internals(host).getMemoryGroupUsage();
        }
        return { exitCode, undeclaredExit, stdout, stderr, diagnostics, groups: groups.length };
      } finally { await host.destroy(); }
    }, { repository, directory, backend, program: PSYNC_GUEST_PATH, undeclared: PSYNC_UNDECLARED_PATH, rejected: PSYNC_REJECTED });

    writeFileSync(info.outputPath("result.json"), JSON.stringify(result, null, 2) + "\n");
    expect(result.undeclaredExit).toBe(0);
    expect(result.exitCode, result.stdout + result.stderr).toBe(0);
    expect(checkPsyncSemantics(result.stdout), result.stdout).toEqual([]);
    expect(result.stderr).toBe("");
    expect(result.diagnostics).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(result.groups).toBe(0);
  });
}
