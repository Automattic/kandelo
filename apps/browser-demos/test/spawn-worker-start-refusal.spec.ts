/**
 * Browser peer of host/test/spawn-worker-start-refusal.test.ts.
 *
 * Chromium throws `DataCloneError: Data cannot be cloned, out of memory` from
 * a Worker's start message when it refuses resources. A posix_spawn child
 * whose Worker cannot start must die of SIGKILL, the signal the kernel
 * decides for a refused start, while the computer keeps running.
 */
import { expect, test } from "../playwright-test";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const browserKernelModulePath = resolve(
  here,
  "../../../host/src/owner/browser/computer.ts",
);
const imageFsModulePath = resolve(
  here,
  "../../../images/vfs/lib/kandelo-image-fs.ts",
);
const imageModuleWasmPath = resolve(
  here,
  "../../../local-binaries/kandelo_image_module32.wasm",
);
const refusalProgramPath = resolve(
  here,
  "../../../local-binaries/programs/wasm32/spawn-worker-start-refusal.wasm",
);

test("a posix_spawn child whose Worker cannot start dies of SIGKILL", async ({
  page,
  baseURL,
}) => {
  test.setTimeout(120_000);
  expect(baseURL).toBeTruthy();
  const asViteUrl = (path: string) => new URL(`/@fs/${path}`, baseURL).href;
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);

  const result = await page.evaluate(async ({
    browserKernelModuleUrl,
    imageFsModuleUrl,
    imageModuleBytes,
    programBytes,
  }) => {
    const { BrowserComputer } = await import(
      /* @vite-ignore */ browserKernelModuleUrl
    );
    const { KandeloImageFs } = await import(
      /* @vite-ignore */ imageFsModuleUrl
    );
    const decoder = new TextDecoder();
    let stdout = "";
    const diagnostics: Array<{
      status?: number;
      source: string;
      message: string;
    }> = [];
    const image = KandeloImageFs.create(new Uint8Array(imageModuleBytes));
    image.mkdir("/bin", 0o755);
    image.createFileWithOwner(
      "/bin/spawn-worker-start-refusal",
      0o755,
      0,
      0,
      new Uint8Array(programBytes),
    );
    const kernel = new BrowserComputer({
      maxWorkers: 4,
      onStdout: (_pid: number, data: Uint8Array) => {
        stdout += decoder.decode(data);
      },
      onHostDiagnostic: (diagnostic: {
        status?: number;
        source: string;
        message: string;
      }) => diagnostics.push(diagnostic),
    });
    await kernel.start({ from: await image.saveImage() });
    try {
      const exitCode = await (await kernel.spawn(
        new Uint8Array(programBytes).buffer,
        ["spawn-worker-start-refusal"],
        { env: ["KANDELO_TEST_SPAWN_WORKER_START_FAILURE=once"] },
      )).exit;
      return { exitCode, stdout, diagnostics };
    } finally {
      await kernel.destroy();
    }
  }, {
    browserKernelModuleUrl: asViteUrl(browserKernelModulePath),
    imageFsModuleUrl: asViteUrl(imageFsModulePath),
    imageModuleBytes: Array.from(readFileSync(imageModuleWasmPath)),
    programBytes: Array.from(readFileSync(refusalProgramPath)),
  });

  // The parent reaped a SIGKILL death, then a later spawn on the same
  // computer started and exited normally.
  expect(result.stdout).toContain("REFUSED: signaled sig=9");
  expect(result.stdout).toContain("SECOND: exited status=7");
  expect(result.stdout).toContain("PASS: SPAWN_WORKER_START_REFUSAL");
  expect(result.exitCode).toBe(0);
  expect(result.diagnostics).toEqual([
    expect.objectContaining({
      source: "posix_spawn Worker start",
      status: 128 + 9,
      message: expect.stringMatching(
        /pid=\d+: Worker could not start: .*injected posix_spawn Worker start failure/,
      ),
    }),
  ]);
});
