import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { compileSdkFixture } from "../../../host/test/support/compile-sdk-fixture";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// Real mouse events on the page reach both of the computer's mouse devices.

test.use({ serviceWorkers: "block", viewport: { width: 800, height: 600 } });

let fixture: ReturnType<typeof compileSdkFixture>;
test.beforeAll(() => {
  test.setTimeout(120_000);
  fixture = compileSdkFixture(new URL("../../../host/test/fixtures/pointer-devices.c", import.meta.url));
});
test.afterAll(() => fixture?.cleanup());

test("a real mouse moves, clicks and turns the computer's pointer", async ({ page, baseURL }) => {
  const image = KandeloImageFs.create();
  let imageBytes: Uint8Array;
  try {
    image.mkdir("/bin", 0o755);
    image.writeFile("/bin/pointer-devices", readFileSync(fixture.programPath), 0o755);
    imageBytes = await image.saveImage();
  } finally {
    image.reset();
  }
  await page.route("**/__pointer_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__pointer_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const moduleUrl = (path: string) =>
    new URL(`/@fs/${fileURLToPath(new URL(path, import.meta.url))}`, baseURL).href;
  await page.evaluate(async (urls) => {
    const { BrowserComputer, internals } = await import(/* @vite-ignore */ urls.kernel);
    const { BrowserInputSource } = await import(/* @vite-ignore */ urls.input);
    const append = (data: Uint8Array) => { state.output += new TextDecoder().decode(data); };
    const kernel = new BrowserComputer({ onStdout: (_pid: number, data: Uint8Array) => append(data), onStderr: (_pid: number, data: Uint8Array) => append(data) });
    const state = (window as any).__pointer = { output: "", kernel, exit: null as any };
    await kernel.start({
      from: new Uint8Array(await (await fetch("/__pointer_image")).arrayBuffer()),
      kernel: await (await fetch("/__pointer_kernel")).arrayBuffer(),
    });
    internals(kernel).attachInputSource(new BrowserInputSource(window));
    state.exit = (await kernel.spawn("/bin/pointer-devices", ["pointer-devices", "2"], {})).exit;
  }, {
    kernel: moduleUrl("../../../host/src/owner/browser/computer.ts"),
    input: moduleUrl("../../../host/src/input/browser-input-source.ts"),
  });
  try {
    const output = () => page.evaluate(() => (window as any).__pointer.output as string);
    await expect.poll(output).toContain("READY\n");
    const [width, height] = await page.evaluate(() => [innerWidth, innerHeight]);
    // The mouse reader's cursor starts in the middle of the screen.
    await page.mouse.move(width / 2 + 10, height / 2 - 20);
    await page.mouse.down();
    await page.mouse.move(width / 2 + 210, height / 2 - 20);
    await page.mouse.up();
    await page.mouse.wheel(0, 120);
    await page.mouse.click(0, 0, { button: "right" });
    expect(await page.evaluate(() => (window as any).__pointer.exit), await output()).toBe(0);
    const lines = (await output()).trim().split("\n").slice(1);
    const axis = (pixel: number, extent: number) => Math.ceil(pixel * 65535 / (extent - 1));
    expect(lines.filter((line) => !line.startsWith("mouse"))).toEqual([
      `at 0 ${axis(width / 2 + 10, width)}`, `at 1 ${axis(height / 2 - 20, height)}`,
      "key 272 1",
      `at 0 ${axis(width / 2 + 210, width)}`,
      "key 272 0",
      "wheel 8 -1",
      "at 0 0", "at 1 0",
      "key 273 1", "key 273 0",
    ]);
    const mouse = lines.filter((line) => line.startsWith("mouse")).map((line) => line.split(" ").slice(1).map(Number));
    expect(mouse.slice(0, 6)).toEqual([
      [10, 20, 0], [0, 0, 1], [127, 0, 1], [73, 0, 1], [0, 0, 0], [-128, 127, 0],
    ]);
    // Up in the corner, all the way from the middle.
    expect(mouse.reduce(([x, y], [dx, dy]) => [x + dx, y + dy], [0, 0])).toEqual([-width / 2, height / 2]);
    expect(mouse.slice(-2)).toEqual([[0, 0, 2], [0, 0, 0]]);
  } finally {
    await page.evaluate(() => (window as any).__pointer.kernel.destroy());
  }
});
