import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/node/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// A saved computer's limits are on its disk, so they reach the kernel after it
// has started and before its first process.
let program: ReturnType<typeof compileSdkFixture> | undefined;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  program = compileSdkFixture(new URL("../../../programs/exec-child.c", import.meta.url));
});
test.afterAll(() => program?.cleanup());

test("limits set after the start decide how large a program may be", async ({ page, baseURL }) => {
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.writeFile("/bin/program", readFileSync(program!.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__limits_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__limits_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/web/src/browser-kernel-host.ts", import.meta.url));
  const result = await page.evaluate(async ({ url }) => {
    const { BrowserKernel } = await import(/* @vite-ignore */ url);
    const kernel = new BrowserKernel({ kernelOwnedFs: true, maxMemoryPages: 1024 });
    const start = async (): Promise<string> => {
      try {
        const { exit } = await kernel.spawnFromVfs("/bin/program", ["program"]);
        return `exit ${await exit}`;
      } catch (error) {
        return /errno \d+/.exec(String(error))?.[0] ?? String(error);
      }
    };
    try {
      await kernel.initFromImage({
        kernelWasm: await (await fetch("/__limits_kernel")).arrayBuffer(),
        vfsImage: new Uint8Array(await (await fetch("/__limits_image")).arrayBuffer()),
      });
      await kernel.setProcessLimits({ maxMemoryPages: 32, maxWorkers: 4 });
      const small = await start();
      await kernel.setProcessLimits({ maxMemoryPages: 1024, maxWorkers: 4 });
      return { small, large: await start() };
    } finally {
      await kernel.destroy();
    }
  }, { url: new URL(`/@fs${module}`, baseURL).href });
  // The program ends with 42.
  expect(result).toEqual({ small: "errno 12", large: "exit 42" });
});
