import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/node/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/node/test/exec-request.test.ts.
let probe: ReturnType<typeof compileSdkFixture> | undefined;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  probe = compileSdkFixture(new URL("../../../host/test/fixtures/exec-request.c", import.meta.url));
});
test.afterAll(() => probe?.cleanup());

test("exec refuses a bad request with its errno and passes a good one on unchanged", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.writeFile("/bin/probe", readFileSync(probe!.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__exec_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__exec_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/web/src/browser-kernel-host.ts", import.meta.url));
  const result = await page.evaluate(async (url) => {
    const { BrowserKernel } = await import(/* @vite-ignore */ url);
    let stdout = "";
    const kernel = new BrowserKernel({ kernelOwnedFs: true,
      onStdout: (data: Uint8Array) => { stdout += new TextDecoder().decode(data); },
    });
    try {
      await kernel.initFromImage({
        kernelWasm: await (await fetch("/__exec_kernel")).arrayBuffer(),
        vfsImage: new Uint8Array(await (await fetch("/__exec_image")).arrayBuffer()),
      });
      const program = await kernel.spawnFromVfs("/bin/probe", ["probe"]);
      return { status: await program.exit, stdout };
    } finally {
      await kernel.destroy();
    }
  }, new URL(`/@fs${module}`, baseURL).href);
  expect(result).toEqual({ status: 0, stdout: "refusals ok\nfrom a directory\nfrom a descriptor\nfrom here\nfrom a script\n" });
});
