import { test } from "./support/persistent-page";
import { setInternalsOpen } from "./support/dock";
import { expect, type Page } from "../playwright-test";
import { gotoMachineOrSkip } from "./support/kandelo-machine";
import { typePhysicalText } from "./support/physical-typing";

async function openInternals(page: Page) {
  await setInternalsOpen(page, true);
}

async function syslogText(page: Page): Promise<string> {
  const lines = await page.locator(".ksys-line").allInnerTexts();
  return lines.join("\n");
}

async function terminalText(page: Page): Promise<string> {
  const count = await page.locator(".xterm-rows").count();
  if (count === 0) return "";
  return page.locator(".xterm-rows").first().evaluate((n) => n.textContent ?? "");
}

test("Kandelo sdl2 demo (editor left + shader right, ESC quits)", async ({ page }) => {
  test.setTimeout(240_000);

  await page.addInitScript(() => {
    const keyRecords: Array<[number, number]> = [];
    Object.assign(globalThis, { __candidateSdlKeys: keyRecords });
    const post = Worker.prototype.postMessage;
    Worker.prototype.postMessage = function (message: any, ...rest: any[]) {
      const inputs = message?.type === "input_event_batch_inject" ? message.records
        : message?.type === "input_event_inject" ? [message] : [];
      for (const input of inputs) {
        if (input.device === 0 && input.ev_type === 1) keyRecords.push([input.code, input.value]);
      }
      return Reflect.apply(post, this, [message, ...rest]);
    };
  });
  await gotoMachineOrSkip(page, "sdl2");

  await openInternals(page);
  await expect
    .poll(() => syslogText(page), { timeout: 90_000 })
    // The image's `init.shellCommand` is what launches this machine's
    // program now, so the host logs the command it ran rather than an
    // app-side demo name.
    .toMatch(/running \/usr\/bin\/sdl2/);

  // Internals inspection is not the graphics endpoint. Close it normally
  // before sampling; placeholder invisibility alone does not prove a flip.
  await setInternalsOpen(page, false);
  const graphics = page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true });
  if (await graphics.getAttribute("aria-current") !== "true") await graphics.click();
  const surface = page.locator(".kmachine-primary-slot:not(.is-hidden) .kmodeset-surface").first();
  const canvas = surface.locator(".kmodeset-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 30_000 });
  const kmsState = () => page.locator(".kmodeset-surface").evaluateAll(elements => ({
    owner: Number(elements[0]?.getAttribute("data-kms-owner-pid")),
    presents: Number(elements[0]?.getAttribute("data-kms-present-count")),
  }));
  let firstPresent: number | undefined;
  await expect.poll(async () => {
    const { owner, presents: count } = await kmsState();
    if (!(owner > 0 && count > 0)) return false;
    firstPresent ??= count;
    return count > firstPresent;
  }, { timeout: 90_000, message: "actual KMS owner and advancing presented frames" }).toBe(true);

  /* Wait for the app's FIRST presented frame before sampling anything.
   * "running /usr/bin/sdl2" only means the process launched: between that and
   * the first drmModePageFlip sit EGL/WebGL2 context creation, shader
   * compiles, the text-atlas bake, and the sound-shader tile
   * prerender + readback — under CI's software GL (SwiftShader) that
   * init can outlast the whole sampling window, so sampling
   * immediately just screenshots the Modeset pane's static
   * "waiting for PAGE_FLIP" placeholder and fails as "not animating".
   * The pane unmounts the placeholder exactly when the KMS stats SAB
   * reports the first flip. */
  await expect(
    page.getByText(/Waiting for PAGE_FLIP on CRTC/),
  ).toBeHidden({ timeout: 90_000 });

  /* The Modeset pane uses transferControlToOffscreen (see
   * apps/browser-demos/pages/kandelo/panes/Modeset.tsx), which makes
   * in-page drawImage(canvas, 0, 0) + getImageData unreliable on the
   * placeholder canvas, and canvas.screenshot() returns the CSS
   * bounding box (including letterbox background) at a size that
   * differs from the canvas backing buffer. Use PNG byteLength
   * variance instead:
   *   - Full-frame: an animating shader on the right pane compresses
   *     to different sizes across frames; a static (or blank) canvas
   *     does not.
   *   - Left-half clip: text glyph rendering produces a much larger
   *     PNG than a flat-gray clear. If the editor never drew, the
   *     left half compresses to ~1-2 KB; with text it lands well
   *     above 3 KB even with cursor blink off. */
  const fullSizes: number[] = [];
  const leftSizes: number[] = [];
  type SampleTiming = { start: number; fullEnd?: number; leftEnd?: number; fullBytes?: number; leftBytes?: number };
  const sampleTimings: SampleTiming[] = [];
  const bb = await canvas.boundingBox();
  if (!bb) throw new Error("canvas bounding box unavailable");
  const leftClip = {
    x: bb.x,
    y: bb.y,
    width: Math.floor(bb.width / 2),
    height: bb.height,
  };
  /* Sample until byte-size variance appears instead of a fixed
   * 6×500 ms schedule: under software GL the app may present only a
   * few frames per second, so animation evidence needs a deadline,
   * not a fixed sample count. */
  try {
    await expect
      .poll(
        async () => {
          await page.waitForTimeout(500);
          const timing: SampleTiming = { start: Date.now() };
          sampleTimings.push(timing);
          const full = await canvas.screenshot();
          timing.fullEnd = Date.now(); timing.fullBytes = full.byteLength;
          const left = await page.screenshot({ clip: leftClip });
          timing.leftEnd = Date.now(); timing.leftBytes = left.byteLength;
          fullSizes.push(full.byteLength);
          leftSizes.push(left.byteLength);
          return Math.max(...fullSizes) - Math.min(...fullSizes);
        },
        { timeout: 30_000, message: "right pane PNG sampling did not establish animation within 30 s; see sample counts/timings" },
      )
      .toBeGreaterThan(400);
    expect(fullSizes.length, "animation requires at least two completed PNG pairs").toBeGreaterThanOrEqual(2);
  } finally {
    await test.info().attach("sdl-animation-samples.json", {
      body: JSON.stringify({ fullSizes, leftSizes, sampleTimings }, null, 2), contentType: "application/json",
    });
  }
  for (const sz of fullSizes) {
    expect(
      sz,
      `canvas frame too small (blank?); fullSizes=${fullSizes.join(",")}`,
    ).toBeGreaterThan(3_500);
  }
  /* Left half should be much bigger than a flat-gray PNG because
   * Inconsolata glyphs add high-frequency detail. A flat-color
   * rectangle of this size compresses to a few hundred bytes; with
   * baked text we expect >3 KB consistently. */
  for (const sz of leftSizes) {
    expect(
      sz,
      `left pane has no editor content; leftSizes=${leftSizes.join(",")}`,
    ).toBeGreaterThan(3_000);
  }

  /* ESC exits through the ordinary keyboard source. */
  await canvas.focus();
  const presentBeforeExit = (await kmsState()).presents;
  await page.keyboard.press("Escape");

  try {
    await expect(page.getByRole("button", { name: "Terminal", exact: true }))
      .toHaveAttribute("aria-current", "true", { timeout: 30_000 });
  } catch (error) {
    const state = await page.evaluate(() => ({
      keys: (globalThis as any).__candidateSdlKeys,
      focused: document.activeElement?.className,
      audio: document.querySelector("[data-audio-state]")?.getAttribute("data-audio-state"),
    }));
    await page.getByRole("button", { name: "Terminal", exact: true }).click();
    await test.info().attach("sdl2-exit", {
      body: JSON.stringify({ ...state, ...await kmsState(), presentBeforeExit, terminal: await terminalText(page) }),
      contentType: "application/json",
    });
    throw error;
  }
  await expect(canvas).toBeHidden();
  await expect.poll(() => page.evaluate(() => document.activeElement?.classList.contains("xterm-helper-textarea")))
    .toBe(true);

  await openInternals(page);
  await expect
    .poll(() => syslogText(page), { timeout: 30_000 })
    .toMatch(/sdl2 exited/);
  expect(await syslogText(page), "sdl2 reported failure")
    .not.toMatch(/sdl2 failed/);

  /* Return from the explicit Internals inspection above. The automatic
   * handoff was already checked before that manual navigation. */
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await expect(page.locator(".xterm-rows").first()).toBeVisible({
    timeout: 30_000,
  });
  await expect
    .poll(() => terminalText(page), { timeout: 30_000 })
    .toMatch(/sdl2: OK frames=\d+ elapsed=\d+ ms exit=esc/);
});

test("KMS primary scanout stays opaque between shader page flips and vblank", async ({ page }) => {
  test.setTimeout(180_000);
  await gotoMachineOrSkip(page, "sdl2");
  const canvas = page.locator(".kmodeset-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 90_000 });
  await expect(page.getByText(/Waiting for PAGE_FLIP on CRTC/)).toBeHidden({ timeout: 90_000 });
  await canvas.focus();
  await page.keyboard.press("Control+KeyA");
  // Why: a constant, translucent shader separates scanout correctness from
  // animation. The primary plane must show its RGB unchanged; alternating
  // opaque vblank and alpha-preserving flip paths expose the page behind it.
  await typePhysicalText(page,
    "void mainImage(out vec4 c,in vec2 p){c=vec4(0.125,0.5,0.25,0.25);}");
  const sample = async () => {
    const box = (await canvas.boundingBox())!;
    const png = await page.screenshot({ clip: {
      x: box.x + box.width * 0.82, y: box.y + box.height * 0.45,
      width: 8, height: 8,
    } });
    return page.evaluate(async (encoded) => {
      const bytes = Uint8Array.from(atob(encoded), c => c.charCodeAt(0));
      const image = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
      const surface = new OffscreenCanvas(image.width, image.height);
      const context = surface.getContext("2d")!;
      context.drawImage(image, 0, 0); image.close();
      const { data } = context.getImageData(0, 0, surface.width, surface.height);
      const total = [0, 0, 0];
      for (let i = 0; i < data.length; i += 4)
        for (let channel = 0; channel < 3; channel++) total[channel] += data[i + channel];
      return total.map(value => Math.round(value / (data.length / 4)));
    }, png.toString("base64"));
  };
  const correct = (rgb: number[]) => rgb.every((value, channel) =>
    Math.abs(value - [32, 128, 64][channel]) <= 3);
  // This also waits for auto-compilation and the startup splash to end.
  await expect.poll(async () => correct(await sample()), { timeout: 30_000 }).toBe(true);
  const samples: number[][] = [];
  for (let frame = 0; frame < 20; frame++) {
    await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => resolve())));
    samples.push(await sample());
  }
  await test.info().attach("primary-scanout-rgb", {
    body: JSON.stringify(samples), contentType: "application/json",
  });
  for (const rgb of samples) expect(correct(rgb), `primary scanout RGB ${rgb}`).toBe(true);
  await canvas.focus();
  await page.keyboard.press("Escape");
  await expect(canvas).toBeHidden({ timeout: 30_000 });
});

test("SDL's default cursor uses the shared KMS cursor plane", async ({ page, browserName }) => {
  test.skip(browserName !== "chromium", "cursor plane acceptance targets Chromium");
  test.setTimeout(180_000);
  await gotoMachineOrSkip(page, "sdl2");
  const canvas = page.locator(".kmodeset-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 90_000 });
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 90_000 });
  const worker = page.workers().find(worker => /browser-kernel-worker-entry/.test(worker.url()));
  expect(worker).toBeTruthy();
  await worker!.evaluate(() => {
    const proto = OffscreenCanvasRenderingContext2D.prototype;
    const put = proto.putImageData;
    // Parameters<> selects only the final overload. Preserve both actual
    // call shapes, including the three-argument cursor upload, unchanged.
    proto.putImageData = function (...args:
      [ImageData, number, number] | [ImageData, number, number, number, number, number, number]) {
      const image = args[0];
      if (image.width <= 64 && image.height <= 64) {
        let opaque = 0;
        for (let i = 3; i < image.data.length; i += 4) if (image.data[i]) opaque++;
        (globalThis as any).__kmsCursorProbe = { x: args[1], y: args[2], opaque };
      }
      return Reflect.apply(put, this, args);
    };
  });
  const scanout = page.getByText(/\d+×\d+ · \d+ flips/);
  await expect(scanout).toContainText(/webgl2-gl/i);
  const [, width, height] = (await scanout.innerText()).match(/(\d+)×(\d+)/)!;
  // The pane initially fits a placeholder. Observe the fitted live scanout
  // before deriving page-space pointer coordinates from its bounds.
  await expect.poll(async () => {
    const bounds = (await canvas.boundingBox())!;
    return Math.abs(bounds.width * Number(height) / Number(width) - bounds.height);
  }).toBeLessThan(1);
  const box = (await canvas.boundingBox())!;
  for (const point of [{ x: 180, y: 90 }, { x: 320, y: 160 }]) {
    await page.mouse.move(box.x + point.x, box.y + point.y);
    const expected = { x: point.x * Number(width) / box.width,
      y: point.y * Number(height) / box.height };
    await expect.poll(async () => {
      const cursor = await worker!.evaluate(() => (globalThis as any).__kmsCursorProbe);
      return cursor && Math.abs(cursor.x - expected.x) <= 1 && Math.abs(cursor.y - expected.y) <= 1;
    }).toBe(true);
    expect((await worker!.evaluate(() => (globalThis as any).__kmsCursorProbe)).opaque).toBeGreaterThan(20);
  }
  await page.screenshot({ path: test.info().outputPath("sdl-shared-kms-cursor.png"), scale: "css", clip: box });
});
