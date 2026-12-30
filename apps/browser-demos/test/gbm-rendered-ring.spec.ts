// GBM fronts produced by EGL keep their rendered pixels across swaps,
// ring exhaustion and retirement. The fixture links the SDK sysroot's Rust
// driver (wasm32 only) and runs grouped on a kgpu display computer, where
// its GBM surface's frames are kgpu BOs (Rust GPU slice 8, plan K5).
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { assertFreshGpuExecutor } from "../../../host/test/support/kgpu-executor-fresh";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./support/browser-memory-boundary";

const root = fileURLToPath(new URL("../../../", import.meta.url));
let fixture: ReturnType<typeof compileSdkFixture>;
let grouped: string;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  assertFreshGpuExecutor(root);
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/gbm-rendered-ring.c", import.meta.url),
    ["-lEGL", "-lGLESv2", "-lgbm", "-ldrm"], { arch: "wasm32" });
  grouped = `${fixture.programPath}.grouped.wasm`;
  execFileSync(`${root}/sdk/bin/wasm32-kandelo-shared-memory`, [fixture.programPath, "-o", grouped], { stdio: "pipe" });
});
test.afterAll(() => fixture?.cleanup());

const arch = "wasm32";
test("grouped GBM guest retains rendered fronts across swaps and retirement", async ({ page, baseURL, browser }) => {
  test.setTimeout(90_000);
  const program = readFileSync(grouped);
  const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
  const executorBytes = readFileSync(resolveBinary("kandelo_gpu_executor32.wasm"));
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.writeFile("/bin/probe", program, 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__gbm_kernel", route => route.fulfill({ body: kernelBytes }));
  await page.route("**/__gbm_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.route("**/__gbm_executor.wasm", route => route.fulfill({ body: executorBytes, contentType: "application/wasm" }));
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  await installBrowserMemoryBoundaryProbe(page);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  try {
    const result = await page.evaluate(async url => {
      const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
      const state = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
      // A kgpu display computer with a memory group and the GPU worker's
      // executor; the sink end of the display stays idle.
      const display = new MessageChannel();
      const kernel = new BrowserComputer({
        onStdout: (_pid: number, data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
        onStderr: (_pid: number, data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
        onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
      }, {
        gpuExecutorUrl: "/__gbm_executor.wasm",
        displayPort: display.port1,
      });
      (globalThis as any).__gbmProbe = { kernel, state };
      await kernel.start({
        from: new Uint8Array(await (await fetch("/__gbm_image")).arrayBuffer()),
        kernel: await (await fetch("/__gbm_kernel")).arrayBuffer(),
      });
      const child = await internals(kernel).spawn("/bin/probe", ["probe"],
        { uid: 1000, gid: 1000, groups: [23, 44], memoryGroup: { create: { name: "display", memoryBytes: 512 * 65536, gpu: true, mode: 0o777 }, joinExisting: true } });
      const status = await child.exit;
      await internals(kernel).terminateProcess(child.pid, 0);
      return { ...state, status };
    }, new URL(`/@fs${module}`, baseURL).href);
    expect(result.status, JSON.stringify(result)).toBe(0);
    expect(result.stdout.trim()).toBe("OK GBM rendered fronts survive swaps, exhaustion and retirement");
    expect(result.stderr).toBe("");
    expect(result.diagnostics).toEqual([]);
    const evidence = fileURLToPath(new URL("../../../.scratch/gbm-rendered-ring-guests/", import.meta.url));
    mkdirSync(evidence, { recursive: true });
    const hash = (value: Uint8Array) => createHash("sha256").update(value).digest("hex");
    writeFileSync(`${evidence}/${Date.now()}-${test.info().project.name}-${arch}.json`, JSON.stringify({
      arch, engine: test.info().project.name, version: browser.version(),
      kernelSha256: hash(kernelBytes), programSha256: hash(program), imageSha256: hash(imageBytes), ...result,
    }, null, 2) + "\n");
  } finally {
    await page.evaluate(async () => { await (globalThis as any).__gbmProbe?.kernel.destroy(); });
  }
  expect(await page.evaluate(() => (globalThis as any).__gbmProbe.state.diagnostics)).toEqual([]);
  expect(errors).toEqual([]);
  expect(await memoryBoundaryFailures(page)).toEqual([]);
});
