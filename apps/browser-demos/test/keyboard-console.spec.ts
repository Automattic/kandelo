import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/keyboard-console.test.ts: a real key press on
// the page reaches the program that owns /dev/fb0.

test.use({ serviceWorkers: "block" });

let fixture: ReturnType<typeof compileSdkFixture>;
test.beforeAll(() => {
  test.setTimeout(120_000);
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/keyboard-console.c", import.meta.url));
});
test.afterAll(() => fixture?.cleanup());

for (const [name, mode, bytes] of [
  ["characters", 3, "1b 5b 41 77 17"],
  ["key codes", 2, "67 e7 11 91 1d 11 91 9d"],
] as const) {
  test(`a key press reaches a framebuffer program's terminal as ${name}`, async ({ page, baseURL }) => {
    const image = KandeloImageFs.create();
    let imageBytes: Uint8Array;
    try {
      image.mkdir("/bin", 0o755);
      image.writeFile("/bin/keyboard-console", readFileSync(fixture.programPath), 0o755);
      imageBytes = await image.saveImage();
    } finally {
      image.reset();
    }
    await page.route("**/__keyboard_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
    await page.route("**/__keyboard_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const moduleUrl = (path: string) =>
      new URL(`/@fs/${fileURLToPath(new URL(path, import.meta.url))}`, baseURL).href;
    await page.evaluate(async ({ urls, mode, count }) => {
      const { BrowserKernel } = await import(/* @vite-ignore */ urls.kernel);
      const { BrowserInputSource } = await import(/* @vite-ignore */ urls.input);
      const state = (window as any).__keyboard = { output: "", kernel: null as any, exit: null as any };
      const kernel = state.kernel = new BrowserKernel({});
      await kernel.initFromImage({
        kernelWasm: await (await fetch("/__keyboard_kernel")).arrayBuffer(),
        vfsImage: new Uint8Array(await (await fetch("/__keyboard_image")).arrayBuffer()),
      });
      kernel.attachInputSource(new BrowserInputSource(window), { width: 640, height: 400 });
      const child = await kernel.spawnFromVfs("/bin/keyboard-console",
        ["keyboard-console", String(mode), String(count)], { pty: true });
      kernel.onPtyOutput(child.pid, (data: Uint8Array) => { state.output += new TextDecoder().decode(data); });
      state.exit = child.exit;
    }, {
      urls: {
        kernel: moduleUrl("../../../host/src/browser-kernel-host.ts"),
        input: moduleUrl("../../../host/src/input/browser-input-source.ts"),
      },
      mode,
      count: bytes.split(" ").length,
    });
    try {
      const output = () => page.evaluate(() => (window as any).__keyboard.output as string);
      await expect.poll(output).toContain("READY");
      await page.keyboard.press("ArrowUp");
      await page.keyboard.press("w");
      await page.keyboard.press("Control+w");
      expect(await page.evaluate(() => (window as any).__keyboard.exit), await output()).toBe(0);
      await expect.poll(output).toContain(`tty ${bytes}\r\n`);
      expect(await output()).toContain("keys 103:1 103:0 17:1 17:0 29:1 17:1");
    } finally {
      await page.evaluate(() => (window as any).__keyboard.kernel.destroy());
    }
  });
}
