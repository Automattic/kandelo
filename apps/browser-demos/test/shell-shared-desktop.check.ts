import { expect } from '../playwright-test';
import { test } from './support/persistent-page';
import { gotoMachine, waitForMachineBootInput, vfsImageUrlForProduct } from './support/kandelo-machine';
import { waitForSwayFootPrompt } from './support/sway-foot-prompt';
import { typePhysicalText } from './support/physical-typing';
import { setInternalsOpen } from './support/dock';
import { runTerminalCommand } from './support/terminal-command';
import { currentComputerMetadata } from './support/computer-library';
import { KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE } from '../../../web-libs/kandelo-session/src/kgpu-display';

test.use({ headless: true, deviceScaleFactor: 1, viewport: { width: 1440, height: 1000 } });
test('normal shell image boots grouped Sway, accepts input and reloads ordinary files', async ({ page }, info) => {
  test.setTimeout(360_000);
  const errors: string[] = [], images: string[] = [];
  page.on('pageerror', e => errors.push(e.message));
  page.on('requestfinished', request => { if (/\.(?:kandelo-disk|vfs(?:\.zst)?)$/.test(new URL(request.url()).pathname)) images.push(request.url()); });
  await gotoMachine(page, 'sway');
  await waitForMachineBootInput(page);
  const canvas = page.locator('.kmachine-primary-slot:not(.is-hidden) .kmodeset-canvas').first();
  await expect(canvas).toBeVisible({ timeout: 180_000 });
  await waitForSwayFootPrompt(page, canvas, 1, 180_000);
  await expect(page.getByRole('button', { name: 'Library', exact: true })).toBeEnabled();
  expect(new URL(page.url()).searchParams.get('computer')).not.toBeNull();
  if (!process.env.KANDELO_TEST_MACHINE_URLS) {
    const expectedImage = await vfsImageUrlForProduct(page, 'browser-main-shell');
    expect(images).toContain(new URL(expectedImage, page.url()).href);
  }
  await canvas.focus();
  await expect(canvas).toBeFocused();
  await typePhysicalText(page, "printf 'shell-desktop-persistence' > /home/maker/desktop-proof && sync && printf synced > /tmp/desktop-sync-complete\n", { delay: 30 });
  await info.attach('after-desktop-input', { body: await canvas.screenshot(), contentType: 'image/png' });
  const checkFile = async (directories: string[], name: string, expected: string) => {
    await setInternalsOpen(page, true);
    await page.getByRole('tab', { name: 'VFS', exact: true }).click();
    await page.getByRole('button', { name: '/', exact: true }).click();
    const row = (name: string) => page.locator('.ktable tbody tr').filter({ has: page.locator('td:first-child', { hasText: new RegExp(`^${name}$`) }) }).first();
    for (const directory of directories) await row(directory).click();
    const preview = page.locator('pre').filter({ hasText: expected });
    await expect.poll(async () => {
      await page.getByRole('button', { name: 'refresh', exact: true }).click();
      if (await row(name).count() !== 1) return false;
      await row(name).click(); return preview.isVisible();
    }, { timeout: 30_000 }).toBe(true);
    await setInternalsOpen(page, false);
  };
  // A document reload can kill workers abruptly. Observe sync completion,
  // matching the ordinary computer's filesystem durability contract.
  await checkFile(['tmp/'], 'desktop-sync-complete', 'synced');
  await checkFile(['home/', 'maker/'], 'desktop-proof', 'shell-desktop-persistence');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await waitForMachineBootInput(page);
  await waitForSwayFootPrompt(page, canvas, 1, 180_000);
  await checkFile(['home/', 'maker/'], 'desktop-proof', 'shell-desktop-persistence');
  expect(errors).toEqual([]);
  await info.attach('shell-shared-desktop', { body: await canvas.screenshot(), contentType: 'image/png' });
});

// Rust GPU slice 7 ruling U1: Sway is a kgpu display machine, and an
// ordinary shell computer is not one, so its Sway activity cannot start
// there. The Activities panel says so and keeps Start disabled until slice
// 8 makes every computer a display machine; this check pins that boundary
// (KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE) and that nothing changed in the
// ordinary computer. Slice 8 restores the grouped-activity check.
test('ordinary shell names the slice-8 boundary for the Sway activity', async ({ page }, info) => {
  test.setTimeout(360_000);
  const errors: string[] = [];
  page.on('pageerror', e => errors.push(e.message));
  await gotoMachine(page, 'shell');
  await waitForMachineBootInput(page);
  const terminal = page.locator('.kshell-terminal-slot:not([hidden]) .xterm-rows').first();
  await expect(terminal).toContainText(/maker@[^:\s]+:[^\r\n]*\$\s*$/, { timeout: 180_000 });
  const url = page.url(), computer = await currentComputerMetadata(page);
  await page.getByRole('button', { name: 'Activities', exact: true }).click();
  const panel = page.getByRole('region', { name: 'Installed activities' });
  await panel.getByRole('button', { name: 'Demos', exact: true }).click();
  const sway = panel.locator('[data-image-activity="sway"]');
  await expect(sway).toBeVisible({ timeout: 30_000 });
  await expect(sway).toContainText(KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE);
  await expect(sway.getByRole('button', { name: 'Start', exact: true })).toBeDisabled();
  await info.attach('sway-activity-boundary', { body: await panel.screenshot(), contentType: 'image/png' });
  // The ordinary computer is untouched: no display, same computer, and its
  // shell still runs commands.
  await page.keyboard.press('Escape');
  await expect(page.locator('.kmachine-primary-slot:not(.is-hidden) .kmodeset-canvas')).toHaveCount(0);
  expect((await runTerminalCommand(page, 'true')).exitCode).toBe(0);
  expect(page.url()).toBe(url);
  expect(await currentComputerMetadata(page)).toEqual(computer);
  expect(errors).toEqual([]);
});
