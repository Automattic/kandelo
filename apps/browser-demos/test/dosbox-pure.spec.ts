import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { dosSmokeImage } from "../../../packages/registry/dosbox-pure/test/fixtures";

test.use({ serviceWorkers: "block" });

for (const suspendedShutdown of [false, true]) {
test(`DOSBox Pure interprets VGA, BIOS keyboard and DOS filesystem calls${suspendedShutdown ? " with a suspended audio clock at exit" : ""}`, async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const image = await dosSmokeImage();
  await page.route("**/__dos_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__dos_image", route => route.fulfill({ body: Buffer.from(image) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const moduleUrl = (path: string) => new URL(`/@fs/${fileURLToPath(new URL(path, import.meta.url))}`, baseURL).href;
  try {
    await page.evaluate(async urls => {
      const { BrowserComputer, internals } = await import(urls.kernel);
      const { attachCanvas } = await import(urls.canvas);
      const { BrowserInputSource } = await import(urls.input);
      const state = { stderr: "", kernel: null as any, child: null as any, detach: null as any };
      (window as any).__dosTest = Object.assign(state, { internals });
      const kernel = state.kernel = new BrowserComputer({
        onStderr: (_pid: number, bytes: Uint8Array) => { state.stderr += new TextDecoder().decode(bytes); },
      });
      await kernel.start({
        from: new Uint8Array(await (await fetch("/__dos_image")).arrayBuffer()),
        kernel: await (await fetch("/__dos_kernel")).arrayBuffer(),
      });
      const canvas = document.createElement("canvas");
      canvas.id = "dos-video";
      canvas.tabIndex = 0;
      document.body.replaceChildren(canvas);
      const child = state.child = await kernel.spawn("/usr/bin/dosbox-pure",
        ["dosbox-pure", "/games/dosbox.conf"], {
          pty: true, uid: 1000, gid: 1000, groups: [23, 29, 44],
          env: ["HOME=/home/player", "XDG_DATA_HOME=/home/player/data"],
        });
      child.exit.catch(() => {});
      kernel.onPtyOutput(child.pid, (bytes: Uint8Array) => {
        state.stderr += new TextDecoder().decode(bytes);
      });
      state.detach = attachCanvas(canvas, internals(kernel).framebuffers, child.pid, { getProcessMemory: () => undefined });
      internals(kernel).attachInputSource(new BrowserInputSource(canvas, { pointer: false }));
    }, {
      kernel: moduleUrl("../../../host/src/owner/browser/computer.ts"),
      canvas: moduleUrl("../../../host/src/framebuffer/canvas-renderer.ts"),
      input: moduleUrl("../../../host/src/input/browser-input-source.ts"),
    });
    await expect.poll(() => page.evaluate(async () => Array.from(
      await (window as any).__dosTest.kernel.readFileFromVfs("/games/READY.TXT") ?? [])),
      { timeout: 60_000 }).toEqual([1]);
    const canvas = page.locator("#dos-video");
    await expect.poll(() => canvas.evaluate((element: HTMLCanvasElement) => {
      const pixel = element.getContext("2d")!.getImageData(320, 200, 1, 1).data;
      return pixel[0] > 100 && pixel[1] < 20 && pixel[2] < 20;
    }), { timeout: 30_000 }).toBe(true);
    await canvas.focus();
    await page.keyboard.down("a");
    await expect.poll(() => page.evaluate(async () => Array.from(
      await (window as any).__dosTest.kernel.readFileFromVfs("/games/RESULT.TXT") ?? [])),
      { timeout: 30_000 }).toEqual([0x61]);
    await page.keyboard.up("a");
    if (suspendedShutdown) {
      await page.evaluate(async () => {
        const { kernel, internals } = (window as any).__dosTest;
        await internals(kernel).prepareAudio();
        await internals(kernel).suspendAudio();
      });
      await expect.poll(() => page.evaluate(async () => {
        const { producer, consumer, discard } = await (window as any).__dosTest.internals((window as any).__dosTest.kernel).getAudioTransportSnapshot();
        return producer > (consumer > discard ? consumer : discard);
      })).toBe(true);
    }
    const result = await page.evaluate(async () => {
      const state = (window as any).__dosTest;
      await state.kernel.signalProcess(state.child.pid, 15);
      const exit = await state.child.exit;
      return { exit, stderr: state.stderr, bound: state.internals(state.kernel).framebuffers.get(state.child.pid) !== undefined };
    });
    expect(result.exit, result.stderr).toBe(0);
    expect(result.stderr).toContain("running x86 interpreter");
    expect(result.bound).toBe(false);
  } finally {
    await page.evaluate(async () => {
      const state = (window as any).__dosTest;
      state?.detach?.();
      await state?.kernel?.destroy();
    });
  }
});
}
