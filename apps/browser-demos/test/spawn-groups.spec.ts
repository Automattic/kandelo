import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { output, REFUSED, STARTS } from "../../../host/test/support/spawn-groups";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/spawn-groups.test.ts.
let fixture: ReturnType<typeof compileSdkFixture>;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/spawn-groups.c", import.meta.url));
});
test.afterAll(() => fixture?.cleanup());

test("a program has the groups it is given and no others", async ({ page, baseURL }) => {
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.writeFile("/bin/spawn-groups", readFileSync(fixture.programPath), 0o755);
  const imageBytes = await image.saveImage();
  await page.route("**/__groups_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__groups_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  const { outputs, errors } = await page.evaluate(async ({ url, starts, refused }) => {
    const { BrowserComputer } = await import(/* @vite-ignore */ url);
    let out = "";
    const kernel = new BrowserComputer({
      onStdout: (_pid: number, data: Uint8Array) => { out += new TextDecoder().decode(data); },
    });
    const outputs: string[] = [], errors: unknown[] = [];
    await kernel.start({
      from: new Uint8Array(await (await fetch("/__groups_image")).arrayBuffer()),
      kernel: await (await fetch("/__groups_kernel")).arrayBuffer(),
    });
    try {
      for (const options of starts) {
        out = "";
        await (await kernel.spawn("/bin/spawn-groups", ["spawn-groups"], options)).exit;
        outputs.push(out);
      }
      for (const options of refused) {
        errors.push(await kernel.spawn("/bin/spawn-groups", ["spawn-groups"], options)
          .then(() => "started", (error: { errno?: number }) => error.errno));
      }
      return { outputs, errors };
    } finally {
      await kernel.destroy();
    }
  }, { url: new URL(`/@fs${module}`, baseURL).href, starts: STARTS.map(({ options }) => options), refused: REFUSED });
  expect(outputs).toEqual(STARTS.map(({ has }) => output(has)));
  expect(errors).toEqual(REFUSED.map(() => 22));
});
