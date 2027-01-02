import { test } from "./support/persistent-page";
import { expect, type Locator, type Page } from "../playwright-test";
import { gotoComputerOrSkip } from "./support/kandelo-computer";
import { kmsGeometry, modePixelToClient, modePixels, moveOnFrames, sinkCanvas } from "./support/kms-geometry";
import { armReplayCapture, markReplayCapture } from "./support/kgpu-replay-capture";

/** Sample the actually presented canvas, including OffscreenCanvas scanout. */
async function fluidPixels(page: Page, canvas: Locator): Promise<number[]> {
  const png = await canvas.screenshot();
  return page.evaluate(async (base64) => {
    const bytes = Uint8Array.from(atob(base64), char => char.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
    const context = new OffscreenCanvas(64, 64).getContext("2d")!;
    context.drawImage(bitmap, 0, 0, 64, 64);
    bitmap.close();
    return Array.from(context.getImageData(0, 0, 64, 64).data);
  }, png.toString("base64"));
}

function coloredPixels(pixels: number[]): number {
  let count = 0;
  for (let i = 0; i < pixels.length; i += 4) {
    const high = Math.max(pixels[i], pixels[i + 1], pixels[i + 2]);
    const low = Math.min(pixels[i], pixels[i + 1], pixels[i + 2]);
    if (high > 64 && high - low > 40) count++;
  }
  return count;
}

function changedPixels(before: number[], after: number[]): number {
  let count = 0;
  for (let i = 0; i < before.length; i += 4) {
    if (Math.max(Math.abs(before[i] - after[i]), Math.abs(before[i + 1] - after[i + 1]),
      Math.abs(before[i + 2] - after[i + 2])) > 8)
      count++;
  }
  return count;
}

test("Kandelo modeset demo commits PAGE_FLIPs through /dev/dri/card0", async ({ page }) => {
  test.setTimeout(300_000);

  await armReplayCapture(page);
  await gotoComputerOrSkip(page, "modeset");

  const modesetControls = page
    .locator(".kdemo-surface-controls")
    .filter({ has: page.locator(".kdemo-surface-title", { hasText: /MODESET/ }) })
    .first();
  await expect(modesetControls).toBeVisible({ timeout: 180_000 });

  // The dock status strip carries the modeset PAGE_FLIP counter.
  await expect
    .poll(() => modesetControls.innerText(), { timeout: 180_000 })
    .toMatch(/[1-9]\d*\s+flips/i);

  const canvas = page.locator(".kcomputer-view-primary-slot:not(.is-hidden) .kmodeset-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 60_000 });
  // Locator screenshots include overlays. A download card is not fluid dye.
  await expect(page.getByRole("complementary", { name: "Download status" }))
    .toBeHidden({ timeout: 60_000 });

  // Let the seeded startup dye fall below the SAME strict color criterion;
  // fresh color after this boundary must be replenished by ordinary input.
  await expect.poll(async () => coloredPixels(await fluidPixels(page, canvas)),
    { timeout: 60_000, intervals: [1_000, 2_000, 5_000] }).toBe(0);
  const flips = async () => Number(/(\d+)\s+flips/i.exec(await modesetControls.innerText())?.[1] ?? 0);
  // The drag runs between two mode pixels, aimed through the published
  // geometry, and its dye must be there: modeset reads relative PS/2
  // motion, so dye anywhere else means the pane's estimate of its cursor
  // is off (it once started at a fixed 1920 x 1080 centre, and every drag
  // landed up and to the left on a pane-sized mode).
  const { mode } = await kmsGeometry(page);
  const aimA = { x: Math.round(mode.width * 0.45), y: Math.round(mode.height * 0.55) };
  const aimB = { x: Math.round(mode.width * 0.51), y: Math.round(mode.height * 0.51) };
  const centre = { x: Math.round((aimA.x + aimB.x) / 2), y: Math.round((aimA.y + aimB.y) / 2) };
  const half = Math.round(Math.min(mode.width, mode.height) * 0.1);
  const dyeAtDrag = async () =>
    coloredPixels(await modePixels(page, canvas, centre.x - half, centre.y - half, 2 * half, 2 * half));
  const pointA = await modePixelToClient(page, canvas, aimA.x, aimA.y);
  const pointB = await modePixelToClient(page, canvas, aimB.x, aimB.y);
  await canvas.focus();
  await page.mouse.move(pointA.x, pointA.y);
  let first: number[] = [];
  let right = true;
  let near = 0;
  try {
    await page.mouse.down();
    // A fast DOWN/move/UP can fit between guest frames: drain_mouse then
    // sees the final released state and emits no splat. Keep moving while
    // held and observe real PAGE_FLIPs before releasing, without a sleep.
    await expect.poll(async () => {
      const beforeMotion = await flips();
      // One step per animation frame, on every engine (moveOnFrames).
      await moveOnFrames(page, right ? pointA : pointB, right ? pointB : pointA, 8);
      right = !right;
      await expect.poll(flips, { timeout: 10_000, intervals: [50, 100, 250] })
        .toBeGreaterThan(beforeMotion + 1);
      first = await fluidPixels(page, canvas);
      near = await dyeAtDrag();
      return Math.min(coloredPixels(first), near);
    }, { timeout: 60_000, intervals: [1_000, 2_000, 5_000], message: "dye at the drag" }).toBeGreaterThan(16);
    // The replay ends with the dye at the drag, where this spec put it.
    // Marked after the later "changed pixels" check, the dye had advected
    // by the time of the mark (Task 11's first recording).
    await markReplayCapture(page, "modeset-frame");
  } finally {
    await page.mouse.up();
  }
  await expect
    .poll(async () => changedPixels(first, await fluidPixels(page, canvas)),
      { timeout: 60_000, intervals: [1_000, 2_000, 5_000] })
    .toBeGreaterThan(16);
});

// Play-through (Rust GPU slice 7 Task 6): a person resizes the browser
// while the fluid runs. After each resize the display follows the pane, the
// program keeps committing page flips, and a drag at an off-centre mode
// pixel adds dye at that mode pixel: pointer input maps through the resized
// frame. modeset reads its connector mode once at start (programs/modeset.c
// drmModeGetConnector) and keeps it, so it is the presenter's frame that
// follows the pane, with the mode letterboxed in it at the published
// geometry (J12); aims and samples go through that geometry.
test("the fluid keeps flipping and taking input as the pane resizes", async ({ page }) => {
  test.setTimeout(420_000);
  await gotoComputerOrSkip(page, "modeset");
  const modesetControls = page
    .locator(".kdemo-surface-controls")
    .filter({ has: page.locator(".kdemo-surface-title", { hasText: /MODESET/ }) })
    .first();
  await expect.poll(() => modesetControls.innerText(), { timeout: 180_000 }).toMatch(/[1-9]\d*\s+flips/i);
  const canvas = sinkCanvas(page);
  await expect(canvas).toBeVisible({ timeout: 60_000 });
  await expect(page.getByRole("complementary", { name: "Download status" })).toBeHidden({ timeout: 60_000 });
  const flips = async () => Number(/(\d+)\s+flips/i.exec(await modesetControls.innerText())?.[1] ?? 0);
  const pane = page.getByRole("region", { name: "Graphics viewport" });
  const { mode: startMode } = await kmsGeometry(page);
  for (const viewport of [{ width: 800, height: 700 }, { width: 1100, height: 900 }]) {
    await page.setViewportSize(viewport);
    // The published frame is the pane: the modeset profile declares no
    // display scale, so the display is the pane's device pixels
    // (kernel-host's display ResizeObserver), even-aligned. The canvas
    // then fits the pane, and the mode is unchanged.
    let last: unknown;
    const dpr = await page.evaluate(() => devicePixelRatio);
    await expect.poll(async () => {
      const area = (await pane.boundingBox())!;
      const { frame, mode } = await kmsGeometry(page);
      const box = (await canvas.boundingBox())!;
      last = { area, frame, mode, box, dpr };
      return Math.abs(frame.width - area.width * dpr) <= 2 && Math.abs(frame.height - area.height * dpr) <= 2
        && mode.width === startMode.width && mode.height === startMode.height
        && box.width <= area.width + 1 && box.height <= area.height + 1
        && (Math.abs(box.width - area.width) <= 2 || Math.abs(box.height - area.height) <= 2);
    }, { timeout: 30_000, message: `display follows the pane: ${viewport.width}x${viewport.height}` })
      .toBe(true).catch((error: unknown) => {
        console.error(`display did not follow the pane: ${JSON.stringify(last)}`);
        throw error;
      });
    console.log(`modeset resize ${JSON.stringify(viewport)}: ${JSON.stringify(last)}`);
    const before = await flips();
    await expect.poll(flips, { timeout: 30_000 }).toBeGreaterThan(before + 5);
    // An off-centre mode pixel, and its mirror through the centre: a
    // centred scale or letterbox error maps the aim elsewhere, and a mirror
    // error maps it there.
    const aim = { x: Math.round(startMode.width * 0.25), y: Math.round(startMode.height * 0.3) };
    const mirror = { x: startMode.width - aim.x, y: startMode.height - aim.y };
    const half = Math.round(Math.min(startMode.width, startMode.height) * 0.08);
    const dyeAt = async (at: { x: number; y: number }) =>
      coloredPixels(await modePixels(page, canvas, at.x - half, at.y - half, 2 * half, 2 * half));
    // Let earlier dye fade from both windows, then add fresh dye by
    // dragging around the aim. The windows are read from the sink canvas
    // through the geometry, so a page toast over the canvas (WebKit
    // reports a denied pointer lock in one) is not counted as dye.
    await expect.poll(async () => await dyeAt(aim) + await dyeAt(mirror),
      { timeout: 90_000, intervals: [1_000, 2_000, 5_000] }).toBe(0);
    const from = await modePixelToClient(page, canvas, aim.x - half / 2, aim.y);
    const to = await modePixelToClient(page, canvas, aim.x + half / 2, aim.y);
    // The previous drag's click asked for pointer lock (the pane requests
    // it on click), and a locked pointer moves the guest by relative motion
    // with no page position to aim from. Leave it, as a person does with
    // Escape, so the drag below aims with the page pointer. A wrong scale
    // or letterbox in the page-to-mode mapping lands the drag, and its dye,
    // elsewhere.
    await page.evaluate(() => document.exitPointerLock());
    await expect.poll(() => page.evaluate(() => document.pointerLockElement === null)).toBe(true);
    await page.mouse.move(from.x, from.y, { steps: 12 });
    let right = true;
    let near = 0;
    let far = 0;
    try {
      await page.mouse.down();
      await expect.poll(async () => {
        const beforeMotion = await flips();
        await moveOnFrames(page, right ? from : to, right ? to : from, 8);
        right = !right;
        await expect.poll(flips, { timeout: 10_000, intervals: [50, 100, 250] })
          .toBeGreaterThan(beforeMotion + 1);
        [near, far] = [await dyeAt(aim), await dyeAt(mirror)];
        return near;
      }, { timeout: 60_000, intervals: [1_000, 2_000, 5_000] }).toBeGreaterThan(16);
    } catch (error) {
      // Where the dye went instead, as its centroid in mode pixels.
      const all = await modePixels(page, canvas, 0, 0, startMode.width, startMode.height);
      let n = 0, sx = 0, sy = 0;
      for (let i = 0; i < all.length; i += 4) {
        const high = Math.max(all[i]!, all[i + 1]!, all[i + 2]!);
        const low = Math.min(all[i]!, all[i + 1]!, all[i + 2]!);
        if (high > 64 && high - low > 40) { n++; sx += (i / 4) % startMode.width; sy += Math.floor(i / 4 / startMode.width); }
      }
      console.error(`dye not at the aim: ${JSON.stringify({ viewport, aim, from, to, near, far, dye: n, centroid: n ? [sx / n, sy / n] : null })}`);
      throw error;
    } finally {
      await page.mouse.up();
    }
    console.log(`modeset dye ${JSON.stringify({ viewport, aim, near, far })}`);
    expect(near, JSON.stringify({ viewport, near, far })).toBeGreaterThan(far);
  }
});
