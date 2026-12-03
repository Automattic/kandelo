import { test } from "./support/persistent-page";
import { expect, type Locator, type Page } from "../playwright-test";
import { gotoMachineOrSkip } from "./support/kandelo-machine";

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

  await gotoMachineOrSkip(page, "modeset");

  const modesetControls = page
    .locator(".kdemo-surface-controls")
    .filter({ has: page.locator(".kdemo-surface-title", { hasText: /MODESET/ }) })
    .first();
  await expect(modesetControls).toBeVisible({ timeout: 180_000 });

  // The dock status strip carries the modeset PAGE_FLIP counter.
  await expect
    .poll(() => modesetControls.innerText(), { timeout: 180_000 })
    .toMatch(/[1-9]\d*\s+flips/i);

  const canvas = page.locator(".kmachine-primary-slot:not(.is-hidden) .kmodeset-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 60_000 });
  // Locator screenshots include overlays. A download card is not fluid dye.
  await expect(page.getByRole("complementary", { name: "Download status" }))
    .toBeHidden({ timeout: 60_000 });

  // Let the seeded startup dye fall below the SAME strict color criterion;
  // fresh color after this boundary must be replenished by ordinary input.
  await expect.poll(async () => coloredPixels(await fluidPixels(page, canvas)),
    { timeout: 60_000, intervals: [1_000, 2_000, 5_000] }).toBe(0);
  const flips = async () => Number(/(\d+)\s+flips/i.exec(await modesetControls.innerText())?.[1] ?? 0);
  const box = (await canvas.boundingBox())!;
  await canvas.focus();
  await page.mouse.move(box.x + box.width * 0.45, box.y + box.height * 0.55);
  let first: number[] = [];
  let right = true;
  try {
    await page.mouse.down();
    // A fast DOWN/move/UP can fit between guest frames: drain_mouse then
    // sees the final released state and emits no splat. Keep moving while
    // held and observe real PAGE_FLIPs before releasing, without a sleep.
    await expect.poll(async () => {
      const beforeMotion = await flips();
      await page.mouse.move(box.x + box.width * (right ? 0.51 : 0.45),
        box.y + box.height * (right ? 0.51 : 0.55), { steps: 8 });
      right = !right;
      await expect.poll(flips, { timeout: 10_000, intervals: [50, 100, 250] })
        .toBeGreaterThan(beforeMotion + 1);
      first = await fluidPixels(page, canvas);
      return coloredPixels(first);
    }, { timeout: 60_000, intervals: [1_000, 2_000, 5_000] }).toBeGreaterThan(16);
  } finally {
    await page.mouse.up();
  }
  await expect
    .poll(async () => changedPixels(first, await fluidPixels(page, canvas)),
      { timeout: 60_000, intervals: [1_000, 2_000, 5_000] })
    .toBeGreaterThan(16);
});

// Play-through (Rust GPU slice 7 Task 6): a person resizes the browser
// while the fluid runs. After each resize the canvas fits the pane again,
// the program keeps committing page flips, and a drag at the new aim
// still adds dye: pointer input maps through the resized frame.
test("the fluid keeps flipping and taking input as the pane resizes", async ({ page }) => {
  test.setTimeout(420_000);
  await gotoMachineOrSkip(page, "modeset");
  const modesetControls = page
    .locator(".kdemo-surface-controls")
    .filter({ has: page.locator(".kdemo-surface-title", { hasText: /MODESET/ }) })
    .first();
  await expect.poll(() => modesetControls.innerText(), { timeout: 180_000 }).toMatch(/[1-9]\d*\s+flips/i);
  const canvas = page.locator(".kmachine-primary-slot:not(.is-hidden) .kmodeset-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 60_000 });
  await expect(page.getByRole("complementary", { name: "Download status" })).toBeHidden({ timeout: 60_000 });
  const flips = async () => Number(/(\d+)\s+flips/i.exec(await modesetControls.innerText())?.[1] ?? 0);
  const pane = page.getByRole("region", { name: "Graphics viewport" });
  for (const viewport of [{ width: 800, height: 700 }, { width: 1100, height: 900 }]) {
    await page.setViewportSize(viewport);
    // The canvas is fitted into the resized pane along one axis.
    await expect.poll(async () => {
      const [frame, area] = [(await canvas.boundingBox())!, (await pane.boundingBox())!];
      return frame.width <= area.width + 1 && frame.height <= area.height + 1
        && (Math.abs(frame.width - area.width) <= 2 || Math.abs(frame.height - area.height) <= 2);
    }, { timeout: 30_000 }).toBe(true);
    const before = await flips();
    await expect.poll(flips, { timeout: 30_000 }).toBeGreaterThan(before + 5);
    // Let earlier dye fade, then add fresh dye by dragging at the new aim.
    await expect.poll(async () => coloredPixels(await fluidPixels(page, canvas)),
      { timeout: 90_000, intervals: [1_000, 2_000, 5_000] }).toBe(0);
    const box = (await canvas.boundingBox())!;
    await page.mouse.move(box.x + box.width * 0.45, box.y + box.height * 0.55);
    let right = true;
    try {
      await page.mouse.down();
      await expect.poll(async () => {
        const beforeMotion = await flips();
        await page.mouse.move(box.x + box.width * (right ? 0.51 : 0.45),
          box.y + box.height * (right ? 0.51 : 0.55), { steps: 8 });
        right = !right;
        await expect.poll(flips, { timeout: 10_000, intervals: [50, 100, 250] })
          .toBeGreaterThan(beforeMotion + 1);
        return coloredPixels(await fluidPixels(page, canvas));
      }, { timeout: 60_000, intervals: [1_000, 2_000, 5_000] }).toBeGreaterThan(16);
    } finally {
      await page.mouse.up();
    }
  }
});
