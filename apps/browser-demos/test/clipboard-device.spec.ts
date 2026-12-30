import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { buildProgramsFixture, requireBuiltFixtures } from "./support/program-fixtures";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

// The browser half of host/test/clipboard-device.test.ts: how an offer of
// clipboard text and a wait for the desktop's selection end.

test.use({ serviceWorkers: "block" });

test("clipboard offers and copies end in the browser", async ({ page, baseURL }) => {
  const agent = buildProgramsFixture("programs/wasm32/clipboard-device.wasm");
  requireBuiltFixtures([agent]);
  const image = KandeloImageFs.create();
  let imageBytes: Uint8Array;
  try {
    image.mkdir("/bin", 0o755);
    image.writeFile("/bin/clipboard-device", readFileSync(agent), 0o755);
    imageBytes = await image.saveImage();
  } finally {
    image.reset();
  }
  await page.route("**/__clipboard_kernel", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route("**/__clipboard_image", route => route.fulfill({ body: Buffer.from(imageBytes) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  const result = await page.evaluate(async (url) => {
    const { BrowserComputer, internals } = await import(/* @vite-ignore */ url);
    let output = "";
    const append = (bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
    const kernel = new BrowserComputer({ onStdout: (_pid: number, data: Uint8Array) => append(data), onStderr: (_pid: number, data: Uint8Array) => append(data) });
    const printed = async (marker: string) => {
      for (const start = performance.now(); !output.includes(marker);) {
        if (performance.now() - start > 20_000) throw new Error(`no ${marker} in: ${output}`);
        await new Promise(resolve => setTimeout(resolve, 5));
      }
    };
    try {
      await kernel.start({
        from: new Uint8Array(await (await fetch("/__clipboard_image")).arrayBuffer()),
        kernel: await (await fetch("/__clipboard_kernel")).arrayBuffer(),
      });
      const noAgent = await internals(kernel).offerClipboardText("nobody home");
      const child = await kernel.spawn("/bin/clipboard-device", ["clipboard-device"], { stdin: "open" });
      const go = () => kernel.appendStdinData(child.pid, new Uint8Array([0x0a]));
      await printed("CLIPDEV_HELD");
      go();
      await printed("CLIPDEV_WAIT_SMALL");
      const small = await internals(kernel).offerClipboardText("héllo");
      await printed("CLIPDEV_WAIT_LARGE");
      const large = "abcdefghijklmnopqrstuvwxyz".repeat(41_000).slice(0, 1024 * 1024);
      const refused = await internals(kernel).offerClipboardText(large);
      await printed("CLIPDEV_COPY_READY");
      const start = performance.now();
      const nothing = await internals(kernel).waitForGuestClipboardText({ timeoutMs: 100 });
      const waited = performance.now() - start;
      let copy = internals(kernel).waitForGuestClipboardText({ timeoutMs: 20_000 });
      go();
      const copied = await copy;
      await printed("CLIPDEV_COPY_LARGE_READY");
      copy = internals(kernel).waitForGuestClipboardText({ timeoutMs: 20_000 });
      go();
      const copiedLarge = await copy;
      go();
      return {
        noAgent, small, refused, nothing, waited, copied,
        copiedLarge: copiedLarge.ok && copiedLarge.text === large,
        exitCode: await child.exit, output,
      };
    } finally { await kernel.destroy(); }
  }, new URL(`/@fs/${module}`, baseURL).href);
  expect(result, result.output).toMatchObject({
    noAgent: { ok: false, reason: "no-agent" },
    small: { ok: true },
    refused: { ok: false, reason: "agent-error", errno: 5 },
    nothing: { ok: false, reason: "timeout" },
    copied: { ok: true, text: "copié in the guest" },
    copiedLarge: true,
    exitCode: 0,
  });
  expect(result.waited).toBeGreaterThanOrEqual(95);
});
