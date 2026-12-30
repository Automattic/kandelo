import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { everyLine } from "../../../host/test/support/unheard-terminal";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { expect, test } from "../playwright-test";

// The browser half of host/test/unheard-terminal.test.ts.
let program: ReturnType<typeof compileSdkFixture>;
test.beforeAll(() => {
  test.setTimeout(120_000);
  program = compileSdkFixture(new URL("../../../host/test/fixtures/terminal-output.c", import.meta.url));
});
test.afterAll(() => program?.cleanup());

test("a terminal keeps what a program writes until somebody listens", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/terminal-output", readFileSync(program.programPath), 0o755);
  const kernelUrl = new URL("/unheard-kernel.wasm", baseURL).href, imageUrl = new URL("/unheard.image", baseURL).href;
  const bytes = Buffer.from(await image.saveImage());
  await page.route(kernelUrl, (route) => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route(imageUrl, (route) => route.fulfill({ body: bytes }));
  await page.goto(new URL("/pages/test-runner/?minimal=1", baseURL).href);
  await page.waitForFunction(() => window.__testRunnerReady);
  const served = (path: string) =>
    new URL(`/@fs/${fileURLToPath(new URL(path, import.meta.url))}`, baseURL).href;
  const result = await page.evaluate(async ({ computerUrl, helperUrl, kernelUrl, imageUrl }) => {
    const { BrowserComputer } = await import(computerUrl) as typeof import("../../../host/src/owner/browser/computer");
    const { unheardTerminals } = await import(helperUrl) as typeof import("../../../host/test/support/unheard-terminal");
    const [kernel, from] = await Promise.all([kernelUrl, imageUrl].map(async (url) => (await fetch(url)).arrayBuffer()));
    const computer = new BrowserComputer();
    try {
      await computer.start({ from: new Uint8Array(from!), kernel });
      return await unheardTerminals(computer);
    } finally {
      await computer.destroy();
    }
  }, {
    computerUrl: served("../../../host/src/owner/browser/computer.ts"),
    helperUrl: served("../../../host/test/support/unheard-terminal.ts"), kernelUrl, imageUrl,
  });
  const all = everyLine();
  expect(result.late.status).toBe(0);
  expect(result.late.output === all, `${result.late.output.length} of ${all.length} characters`).toBe(true);
  const { status, output } = result.interrupted, kept = output.slice(0, output.indexOf("^C"));
  expect({ status, killed: result.killed }).toEqual({ status: 130, killed: 137 });
  expect(kept.length).toBeGreaterThanOrEqual(64 * 1024);
  expect(all.startsWith(kept) && kept.length < all.length).toBe(true);
});
