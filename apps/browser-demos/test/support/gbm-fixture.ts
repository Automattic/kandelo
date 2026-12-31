import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "../../playwright-test";
import { resolveBinary } from "../../../../host/src/shared/binary-resolver";
import { groupedFixture } from "../../../../host/test/support/grouped-fixture";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./browser-memory-boundary";

export async function runGbmFixture(
  page: Page,
  baseURL: string | undefined,
  programPath: string,
  { grouped = true, args = [] }: { grouped?: boolean; args?: string[] } = {},
) {
  const ordinary = readFileSync(programPath);
  const program = grouped ? groupedFixture(ordinary) : ordinary;
  const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
  const image = KandeloImageFs.create();
  let imageBytes: Uint8Array;
  try {
    image.mkdir("/bin", 0o755);
    image.writeFile("/bin/probe", program, 0o755);
    imageBytes = await image.saveImage();
  } finally {
    image.reset();
  }

  await page.route("**/__gbm_kernel", route => route.fulfill({ body: kernelBytes }));
  await page.route("**/__gbm_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  await installBrowserMemoryBoundaryProbe(page);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../../host/src/owner/browser/computer.ts", import.meta.url));
  const result = await page.evaluate(async ({ url, grouped, args }) => {
    const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
    const state = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
    const kernel = new BrowserComputer({
      onStdout: (_pid: number, data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
      onStderr: (_pid: number, data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
      onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
    });
    let status: number;
    let gpu: { state: string; workersStarted: number } | null;
    try {
      await kernel.start({
        from: new Uint8Array(await (await fetch("/__gbm_image")).arrayBuffer()),
        kernel: await (await fetch("/__gbm_kernel")).arrayBuffer(),
      });
      const child = await internals(kernel).spawn("/bin/probe", ["probe", ...args], {
        uid: 1000, gid: 1000, groups: [23, 44], ...(grouped ? { memoryGroup: { create: { memoryBytes: 2048 * 65536, gpu: true } } } : {}),
      });
      status = await child.exit;
      await internals(kernel).terminateProcess(child.pid, 0);
      gpu = await internals(kernel).getGpuStatus();
    } finally {
      await kernel.destroy();
    }
    return { ...state, status, gpu };
  }, { url: new URL(`/@fs${module}`, baseURL).href, grouped, args });

  const info = test.info();
  const digest = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");
  writeFileSync(info.outputPath("result.json"), JSON.stringify({
    engine: info.project.name, version: page.context().browser()?.version(), grouped, args,
    kernelSha256: digest(kernelBytes), programSha256: digest(program), imageSha256: digest(imageBytes), ...result,
  }, null, 2) + "\n");
  expect(result.diagnostics).toEqual([]);
  expect(errors).toEqual([]);
  expect(await memoryBoundaryFailures(page)).toEqual([]);
  return result;
}
