// Kandelo's GL driver as a shared library (packages/registry/kandelo-gl) on
// each browser's own WebGL 2: a program and a library that both call EGL
// and GLES use one driver, across fork and threads.
// host/test/shared-gl.test.ts runs the same programs over the WebGL 2 test
// double. The driver's calls reach the kernel through one more module here,
// which each engine compiles and links itself, so each has to show it.
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { assertFreshGpuExecutor } from "../../../host/test/support/kgpu-executor-fresh";
import { buildSharedGlFixture, SHARED_GL_PROGRAM, sharedGlOutput, type SharedGlFixture } from "../../../host/test/support/shared-gl-fixture";
import { buildImage } from "../../../host/test/support/shared-library-computer";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./support/browser-memory-boundary";

const root = resolve(import.meta.dirname, "../../..");
let fixture: SharedGlFixture | undefined;
let out: string;

test.beforeAll(async () => {
  test.setTimeout(600_000);
  assertFreshGpuExecutor(root);
  fixture = buildSharedGlFixture();
  out = join(fixture.directory, "served");
  mkdirSync(out);
  for (const variant of ["shared", "mixed", "plugin"] as const) {
    writeFileSync(join(out, `${variant}.image`), await buildImage(fixture.files(variant)));
  }
  for (const name of ["kernel.wasm", "kandelo_gpu_executor32.wasm"]) {
    writeFileSync(join(out, name), readFileSync(resolveBinary(name)));
  }
  writeFileSync(join(out, "index.html"),
    '<!doctype html><title>Shared GL driver</title><link rel="icon" href="data:,">');
});
test.afterAll(() => { if (fixture) rmSync(fixture.directory, { recursive: true, force: true }); });

for (const variant of ["shared", "mixed", "plugin"] as const) {
  test(`one GL driver serves a ${variant} program and its library`, async ({ page }) => {
    test.setTimeout(180_000);
    const pageErrors: string[] = [], consoleErrors: string[] = [];
    page.on("pageerror", (error) => pageErrors.push(error.message));
    page.on("console", (message) => { if (message.type() === "error") consoleErrors.push(message.text()); });
    await installBrowserMemoryBoundaryProbe(page);
    await page.goto(`/@fs${out}/index.html`);
    const result = await page.evaluate(async ({ root, out, variant, program }) => {
      const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
      const [kernelWasm, vfsImage] = await Promise.all(["kernel.wasm", `${variant}.image`]
        .map((name) => fetch(`/@fs${out}/${name}`).then((response) => response.arrayBuffer())));
      let stdout = "", stderr = "";
      const diagnostics: unknown[] = [];
      const host = new BrowserComputer({
        onStdout: (_pid: number, bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); },
        onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
        onHostDiagnostic: (event: unknown) => diagnostics.push(event),
      }, {
        gpuExecutorUrl: `/@fs${out}/kandelo_gpu_executor32.wasm`,
      });
      try {
        await internals(host).start({ from: vfsImage, kernel: kernelWasm, transferImage: true });
        const codes: number[] = [];
        for (let run = 0; run < 2; run++) {
          const { exit } = await internals(host).spawn(program, ["shared-gl"], {
            memoryGroup: { create: { name: "display", memoryBytes: 2048 * 65536, gpu: true, mode: 0o777 }, joinExisting: true },
          });
          codes.push(await exit);
        }
        return { codes, stdout, stderr, diagnostics, libraries: (await internals(host).getWasmModuleCacheStats()).libraries };
      } finally { await host.destroy(); }
    }, { root, out, variant, program: SHARED_GL_PROGRAM });
    expect(result, JSON.stringify([result, consoleErrors])).toEqual({
      codes: [0, 0], stderr: "", diagnostics: [],
      stdout: sharedGlOutput(variant, true).repeat(2),
      // The two runs and their forked children compiled each library once.
      libraries: { compiles: 2, live: 2 },
    });
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
  });
}
