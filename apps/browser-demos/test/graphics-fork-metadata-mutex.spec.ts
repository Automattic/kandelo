import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./support/browser-memory-boundary";

const fixtures = new Map<string, ReturnType<typeof compileSdkFixture>>();
const evidence = mkdtempSync(fileURLToPath(new URL("../../../.scratch/metadata-mutex-guests-", import.meta.url)));
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  for (const arch of ["wasm32", "wasm64"] as const) {
    fixtures.set(arch, compileSdkFixture(new URL("../../../programs/graphics_fork_metadata_mutex.c", import.meta.url), ["-pthread"], { arch, forkInstrument: true }));
  }
});
test.afterAll(() => { for (const fixture of fixtures.values()) fixture.cleanup(); });

for (const arch of ["wasm32", "wasm64"] as const) {
for (const [name, expected] of [
  ["contention", "OK metadata contention"],
  ["locked-fork", "OK metadata locked fork"],
  ["signal-wake", "OK metadata signal wake"],
]) {
test(`normal ${arch} metadata mutex ${name}`, async ({ page, baseURL, browser }) => {
  test.setTimeout(90_000);
  const program = readFileSync(fixtures.get(arch)!.programPath);
  const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.writeFile("/bin/probe", program, 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__metadataMutex_kernel", route => route.fulfill({ body: kernelBytes }));
  await page.route("**/__metadataMutex_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  await installBrowserMemoryBoundaryProbe(page);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  try {
    const result = await page.evaluate(async ({ url, scenario }) => {
      const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
      const state = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
      const kernel = new BrowserComputer({
        onStdout: (_pid: number, data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
        onStderr: (_pid: number, data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
        onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
      });
      (globalThis as any).__metadataMutexProbe = { kernel, state };
      await kernel.start({
        from: new Uint8Array(await (await fetch("/__metadataMutex_image")).arrayBuffer()),
        kernel: await (await fetch("/__metadataMutex_kernel")).arrayBuffer(),
      });
      const child = await kernel.spawn("/bin/probe", ["probe", scenario], { uid: 1000, gid: 1000 });
      const status = await child.exit;
      await internals(kernel).terminateProcess(child.pid, 0);
      return { ...state, status };
    }, { url: new URL(`/@fs${module}`, baseURL).href, scenario: name });
    expect(result.status, JSON.stringify(result)).toBe(0);
    expect(result.stdout.trim()).toBe(expected);
    expect(result.stderr).toBe("");
    expect(result.diagnostics).toEqual([]);
    const hash = (value: Uint8Array) => createHash("sha256").update(value).digest("hex");
    writeFileSync(`${evidence}/${Date.now()}-${test.info().project.name}-${arch}-${name}.json`, JSON.stringify({
      arch, scenario: name, engine: test.info().project.name, version: browser.version(),
      kernelSha256: hash(kernelBytes), programSha256: hash(program), imageSha256: hash(imageBytes), ...result,
    }, null, 2) + "\n");
  } finally {
    await page.evaluate(async () => { await (globalThis as any).__metadataMutexProbe?.kernel.destroy(); });
  }
  expect(await page.evaluate(() => (globalThis as any).__metadataMutexProbe.state.diagnostics)).toEqual([]);
  expect(errors).toEqual([]);
  expect(await memoryBoundaryFailures(page)).toEqual([]);
});
}
}
