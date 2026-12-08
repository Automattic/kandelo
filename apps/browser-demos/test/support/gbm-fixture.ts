import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test, type Page } from "../../playwright-test";
import { resolveBinary } from "../../../../host/src/binary-resolver";
import { groupedFixture } from "../../../../host/test/support/grouped-fixture";
import { KandeloImageFs } from "../../../../images/vfs/lib/kandelo-image-fs";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures } from "./browser-memory-boundary";

export async function runGbmFixture(
  page: Page,
  baseURL: string | undefined,
  programPath: string,
  { grouped = true, args = [], expectedDiagnostics = [] }: {
    grouped?: boolean;
    args?: string[];
    expectedDiagnostics?: { pid: number; source: string; message: string }[];
  } = {},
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
  const module = fileURLToPath(new URL("../../../../host/src/browser-kernel-host.ts", import.meta.url));
  const result = await page.evaluate(async ({ url, grouped, args }) => {
    const { BrowserKernel } = await import(/* @vite-ignore */ url);
    const state = { stdout: "", stderr: "", diagnostics: [] as unknown[] };
    const kernel = new BrowserKernel({
      kernelOwnedFs: true,
      ...(grouped ? { experimentalMemoryGroup: { maximumPages: 2048 } } : {}),
      onStdout: (data: Uint8Array) => { state.stdout += new TextDecoder().decode(data); },
      onStderr: (data: Uint8Array) => { state.stderr += new TextDecoder().decode(data); },
      onHostDiagnostic: (value: unknown) => state.diagnostics.push(value),
    });
    let status: number;
    try {
      await kernel.initFromImage({
        kernelWasm: await (await fetch("/__gbm_kernel")).arrayBuffer(),
        vfsImage: new Uint8Array(await (await fetch("/__gbm_image")).arrayBuffer()),
      });
      const child = await kernel.spawnFromVfs("/bin/probe", ["probe", ...args], {
        uid: 1000, gid: 1000, executionBackend: grouped ? "memory-group" : "ordinary",
      });
      status = await child.exit;
      await kernel.terminateProcess(child.pid, 0);
    } finally {
      await kernel.destroy();
    }
    return { ...state, status };
  }, { url: new URL(`/@fs${module}`, baseURL).href, grouped, args });

  const info = test.info();
  const digest = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex");
  writeFileSync(info.outputPath("result.json"), JSON.stringify({
    engine: info.project.name, version: page.context().browser()?.version(), grouped, args,
    kernelSha256: digest(kernelBytes), programSha256: digest(program), imageSha256: digest(imageBytes), ...result,
  }, null, 2) + "\n");
  expect(result.diagnostics).toEqual(expectedDiagnostics);
  expect(errors).toEqual([]);
  expect(await memoryBoundaryFailures(page)).toEqual([]);
  return result;
}
