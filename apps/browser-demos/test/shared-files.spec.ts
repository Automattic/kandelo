import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/shared-files.test.ts.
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
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  const result = await page.evaluate(async (url) => {
    const { BrowserComputer } = await import(/* @vite-ignore */ url);
    let output = "";
    const add = (data: Uint8Array) => { output += new TextDecoder().decode(data); };
    const kernel = new BrowserComputer({ onStdout: (_pid: number, data: Uint8Array) => add(data), onStderr: (_pid: number, data: Uint8Array) => add(data) });
    try {
      await kernel.start({
        from: new Uint8Array(await (await fetch("/__shared_image")).arrayBuffer()),
        kernel: await (await fetch("/__shared_kernel")).arrayBuffer(),
      });
      const { exit } = await kernel.spawn("/program", ["shared-files", "/tmp", "/program"], { uid: 0, gid: 0 });
      return { status: await exit, output };
    } finally {
      await kernel.destroy();
    }
  }, new URL(`/@fs${module}`, baseURL).href);
  expect(result).toEqual({ status: 0, output: "SHARED_FILES_PASS\n" });
});
