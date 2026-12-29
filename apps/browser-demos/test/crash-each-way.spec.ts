import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/node/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { crashEachWayOutput } from "../../../host/test/support/crash-each-way";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/crash-each-way.test.ts: each engine words its
// traps its own way, and Kandelo knows a crash only by its words.
const source = new URL("../../../host/test/fixtures/crash-each-way.c", import.meta.url);
let fixture: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  fixture = compileSdkFixture(source, ["-pthread", "-O1"], { forkInstrument: true });
});
test.afterAll(() => fixture?.cleanup());

test("every crash ends its program, also in a thread", async ({ page, baseURL }) => {
  test.setTimeout(300_000);
  const kernelBytes = readFileSync(resolveBinary("kernel.wasm"));
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/probe", readFileSync(fixture.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__crash_kernel", route => route.fulfill({ body: Buffer.from(kernelBytes) }));
  await page.route("**/__crash_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/web/src/browser-kernel-host.ts", import.meta.url));
  const result = await page.evaluate(async (url) => {
    const { BrowserKernel } = await import(/* @vite-ignore */ url);
    let stdout = "";
    const kernel = new BrowserKernel({
      onStdout: (data: Uint8Array) => { stdout += new TextDecoder().decode(data); },
    });
    await kernel.initFromImage({
      kernelWasm: await (await fetch("/__crash_kernel")).arrayBuffer(),
      vfsImage: new Uint8Array(await (await fetch("/__crash_image")).arrayBuffer()),
    });
    try {
      const child = await kernel.spawnFromVfs("/bin/probe", ["probe"], { uid: 1000, gid: 1000 });
      const status = await child.exit;
      return { stdout, status };
    } catch (error) {
      return { stdout, status: String(error) };
    } finally {
      await kernel.destroy();
    }
  }, new URL(`/@fs${module}`, baseURL).href);
  expect(result, JSON.stringify(result)).toEqual({ stdout: crashEachWayOutput(false), status: 0 });
});
