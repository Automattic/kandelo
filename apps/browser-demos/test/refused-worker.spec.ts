/**
 * An engine that has no Worker for the child of a fork. The Worker supervisor
 * asks for it, so the test changes `Worker` there, in the script that it runs.
 *
 * WHY TypeScript: only a browser test can take a Worker away from the page.
 */
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";

const inRepository = (path: string) => fileURLToPath(new URL(`../../../${path}`, import.meta.url));

/** No spares, and the second Worker that a program needs is refused. */
// Vite serves the page a small module from the same file, which has its address.
const REFUSE = `if (typeof WorkerGlobalScope !== "undefined") {
  const Engine = self.Worker;
  let needed = 0;
  self.Worker = class extends Engine {
    constructor(...how) {
      // Firefox names what set a timer, too, and so whom a spare is for.
      const { stack } = new Error(), spare = !stack.includes("createWorker") || stack.includes("scheduleRefill");
      if (spare || ++needed === 2) throw new Error("no more threads");
      super(...how);
    }
  };
}
`;

test("fork fails without a child when the browser has no Worker for it", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const { programPath, cleanup } = compileSdkFixture(
    new URL("../../../host/test/fixtures/grouped-sdk-fork-refused.c", import.meta.url), [], { forkInstrument: true });
  const program = Array.from(readFileSync(programPath));
  cleanup();
  const image = Array.from(await KandeloImageFs.create(
    new Uint8Array(readFileSync(inRepository("local-binaries/kandelo_image_module32.wasm")))).saveImage());
  let changed = 0;
  await page.context().route(/\/program\/browser\/program-worker\.ts/, async (route) => {
    const response = await route.fetch();
    changed++;
    await route.fulfill({ response, body: REFUSE + await response.text() });
  });
  await page.goto(new URL("/trap-signal-test.html", baseURL!).href);
  const result = await page.evaluate(async ({ moduleUrl, image, program }) => {
    const { BrowserComputer } = await import(/* @vite-ignore */ moduleUrl);
    const output: string[] = [], text = new TextDecoder();
    const hear = (_pid: number, bytes: Uint8Array) => { output.push(text.decode(bytes)); };
    const kernel = new BrowserComputer({ onStdout: hear, onStderr: hear });
    try {
      await kernel.start({ from: new Uint8Array(image) });
      const status = await (await kernel.spawn(new Uint8Array(program).buffer, ["fork-refused"])).exit;
      return { status, output: output.join("") };
    } finally {
      await kernel.destroy();
    }
  }, { moduleUrl: new URL(`/@fs${inRepository("host/src/owner/browser/computer.ts")}`, baseURL!).href, image, program });
  expect(changed).toBeGreaterThan(0);
  expect(result).toEqual({ status: 0, output: "grouped-sdk-fork-refused PASS\n" });
});
