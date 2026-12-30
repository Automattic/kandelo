import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// host/test/worker-supervisor-boot-area.test.ts says what this is about. A page
// has no environment variables, so the test turns the same hold on in the
// module that the program's Worker loads.
let program: ReturnType<typeof compileSdkFixture> | undefined;
test.use({ serviceWorkers: "block" });
test.beforeAll(() => {
  test.setTimeout(600_000);
  program = compileSdkFixture(new URL("../../../host/test/fixtures/direct-attach.c", import.meta.url), []);
});
test.afterAll(() => program?.cleanup());

test("later programs attach to the kernel after one was killed while it attached", async ({ context, page, baseURL }) => {
  test.setTimeout(120_000);
  const image = KandeloImageFs.create();
  image.mkdir("/bin", 0o755);
  image.mkdir("/tmp", 0o1777);
  image.writeFile("/bin/direct-attach", readFileSync(program!.programPath), 0o755);
  const imageBytes = await image.saveImage();
  let turnedOn = 0;
  await context.route(/\/direct-kernel-instance\.ts/, async route => {
    const response = await route.fetch();
    const code = await response.text();
    const held = code.replace('env("KANDELO_TEST_DIRECT_HOLD_BOOT_AREA")', '"wait"');
    if (held !== code) turnedOn++;
    await route.fulfill({ response, body: held });
  });
  await page.route("**/__boot_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__boot_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async (url) => {
    const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
    const channel = new BroadcastChannel("kandelo-test-boot-area");
    const held = new Promise<void>(resolve => { channel.onmessage = () => resolve(); });
    /** `step`, or the name of the step that never ended. */
    const within = async <T>(name: string, step: Promise<T>): Promise<T> => {
      let timer = 0;
      try {
        return await Promise.race([step, new Promise<never>((_, reject) => {
          timer = window.setTimeout(() => reject(new Error(`${name} hung`)), 30_000);
        })]);
      } finally {
        clearTimeout(timer);
      }
    };
    // A page's `terminate()` returns before the Worker has stopped. Its life
    // lock is free when it has (host/src/supervisor/life-lock.ts).
    const ended = async () => {
      const lives = ((await navigator.locks.query()).held ?? []).map(lock => lock.name ?? "")
        .filter(name => name.startsWith("kandelo-worker-life:"));
      return () => Promise.all(lives.map(name => navigator.locks.request(name, () => {})));
    };
    const kernel = new BrowserComputer();
    try {
      await kernel.start({
        from: new Uint8Array(await (await fetch("/__boot_image")).arrayBuffer()),
        kernel: await (await fetch("/__boot_kernel")).arrayBuffer(),
      });
      const first = await kernel.spawn("/bin/direct-attach", ["direct-attach"]);
      await within("the first program, on its way to the kernel,", held);
      const firstEnded = await ended();
      await within("the end of the first program", internals(kernel).terminateProcess(first.pid));
      await within("the first program's Worker", firstEnded());
      const second = await kernel.spawn("/bin/direct-attach", ["direct-attach"]);
      return await within("the later program", second.exit);
    } finally {
      channel.close();
      await kernel.destroy().catch(() => {});
    }
  }, `/@fs${fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url))}`);
  expect(turnedOn, "the hold is in the module").toBeGreaterThan(0);
  expect(result).toBe(0);
});
