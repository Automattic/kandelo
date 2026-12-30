import { expect, test } from "../playwright-test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { createGoSdkImage, goSdkProbeOutput, goSdkProbeParallelism, goSdkProbePath } from "../../../host/test/fixtures/go-sdk-image";

for (const procs of goSdkProbeParallelism) test(`runs the Go SDK probe with parallelism ${procs}`, async ({ page }) => {
  const probe = process.env.KANDELO_GO_SDK_PROBE;
  test.skip(!probe, "Build the Go SDK probe and set KANDELO_GO_SDK_PROBE");
  test.setTimeout(60_000);

  const image = await createGoSdkImage(probe!);
  const kernelPath = process.env.KANDELO_GO_TEST_KERNEL ?? resolveBinary("kernel.wasm");
  const kernelWasm = "/__go_sdk_kernel.wasm";
  const vfsImage = "/__go_sdk_image.vfs";
  await page.route(kernelWasm, route => route.fulfill({ body: readFileSync(kernelPath) }));
  await page.route(vfsImage, route => route.fulfill({ body: Buffer.from(image) }));
  await page.goto("/trap-signal-test.html");
  const module = resolve(import.meta.dirname, "../../../host/src/owner/browser/computer.ts");
  const sdk = resolve(import.meta.dirname, "../../../sdk/go-runtime-env.js");
  const result = await page.evaluate(async ({ moduleUrl, sdkUrl, kernelUrl, imageUrl, program, procs }) => {
    const { BrowserComputer } = await import(/* @vite-ignore */ moduleUrl);
    const { goRuntimeEnv } = await import(/* @vite-ignore */ sdkUrl);
    const [wasm, image] = await Promise.all(
      [kernelUrl, imageUrl].map(async url => {
        const response = await fetch(url);
        if (!response.ok) throw new Error(`Fixture fetch failed: ${url}`);
        return response.arrayBuffer();
      }),
    );
    let stdout = "";
    let stderr = "";
    const decoder = new TextDecoder();
    const host = new BrowserComputer({
      onStdout: (_pid: number, bytes: Uint8Array) => { stdout += decoder.decode(bytes); },
      onStderr: (_pid: number, bytes: Uint8Array) => { stderr += decoder.decode(bytes); },
    }, {
      memoryProfile: procs === 4 ? "constrained" : undefined,
    });
    try {
      await host.start({ from: new Uint8Array(image), kernel: wasm });
      const hostHint = navigator.hardwareConcurrency;
      // runtime.NumCPU is the processors the kernel reports: the host's, up to
      // the 32 its affinity mask can name. GOMAXPROCS still defaults to 1.
      const cpus = Math.min(Math.max(hostHint || 1, 1), 32);
      const desired = procs === "auto" ? Math.min(hostHint, 2) : procs;
      const env = procs === 1 ? [] : goRuntimeEnv(procs === "auto" ? [] : [`GOMAXPROCS=${procs}`], {
        hostHint,
        budget: procs === "auto" ? 2 : 1,
      });
      const process = await host.spawn(program, [program, String(desired), String(cpus)], { env });
      return { status: await process.exit, stdout, stderr };
    } finally {
      await host.destroy();
    }
  }, { moduleUrl: `/@fs/${module}`, sdkUrl: `/@fs/${sdk}`, kernelUrl: kernelWasm, imageUrl: vfsImage, program: goSdkProbePath, procs });
  expect(result.status, result.stderr).toBe(0);
  expect(result.stdout).toBe(goSdkProbeOutput);
  expect(result.stderr).toBe("");
});
