import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/node/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/node/test/shared-files.test.ts.
let program: ReturnType<typeof compileSdkFixture> | undefined;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  program = compileSdkFixture(new URL("../../../host/test/fixtures/shared-files.c", import.meta.url), [], { forkInstrument: true });
});
test.afterAll(() => program?.cleanup());

test("a shared mapping of a file agrees with descriptors and other processes", async ({ page, baseURL }) => {
  test.setTimeout(180_000);
  const image = KandeloImageFs.create();
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/program", readFileSync(program!.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__shared_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__shared_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/web/src/browser-kernel-host.ts", import.meta.url));
  const result = await page.evaluate(async (url) => {
    const { BrowserKernel } = await import(/* @vite-ignore */ url);
    let output = "";
    const add = (data: Uint8Array) => { output += new TextDecoder().decode(data); };
    const kernel = new BrowserKernel({ onStdout: add, onStderr: add });
    try {
      await kernel.initFromImage({
        kernelWasm: await (await fetch("/__shared_kernel")).arrayBuffer(),
        vfsImage: new Uint8Array(await (await fetch("/__shared_image")).arrayBuffer()),
      });
      const { exit } = await kernel.spawnFromVfs("/program", ["shared-files", "/tmp", "/program"], { uid: 0, gid: 0 });
      return { status: await exit, output };
    } finally {
      await kernel.destroy();
    }
  }, new URL(`/@fs${module}`, baseURL).href);
  expect(result).toEqual({ status: 0, output: "SHARED_FILES_PASS\n" });
});
