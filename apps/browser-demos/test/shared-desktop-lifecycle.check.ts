import { CageSession } from './support/trusted-cage';
import { test } from './support/persistent-page';
import { expect, type Page } from '../playwright-test';
import { gotoMachine, waitForMachineBootInput } from './support/kandelo-machine';
import { configureNewComputer, currentComputerMetadata } from './support/computer-library';
import { setInternalsOpen } from './support/dock';
import { typePhysicalText } from './support/physical-typing';
import { waitForSwayFootPrompt } from './support/sway-foot-prompt';
import { runTerminalCommand } from './support/terminal-command';
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures, memoryBoundaryRealmId } from './support/browser-memory-boundary';
import { writeFileSync } from 'node:fs';

const canvas = (page: Page) => page.locator('.kmachine-primary-slot:not(.is-hidden) .kmodeset-canvas').first();
async function graphics(page: Page) {
  await setInternalsOpen(page, false);
  const button = page.getByLabel('Computer views').getByRole('button', { name: 'Graphics', exact: true });
  if (await button.getAttribute('aria-current') !== 'true') await button.click();
  await canvas(page).focus(); await expect(canvas(page)).toBeFocused();
  const box = await canvas(page).boundingBox(); if (!box) throw Error('No desktop bounds');
  await page.mouse.move(box.x + box.width - 40, box.y + 100);
}
// Observe the intended new tile, not an older prompt whose focus is about
// to move when the new Foot window maps, and the intended workspace, not
// the one a pending Alt+N is about to leave. Otherwise typing can straddle
// shells.
async function rightmostPrompt(page: Page, windows: number, timeout = 120_000, workspaceButton?: number) {
  await waitForSwayFootPrompt(page, canvas(page), windows, timeout,
    { tile: windows - 1, ...(workspaceButton === undefined ? {} : { workspaceButton }) });
}
async function group(page: Page) {
  await setInternalsOpen(page, true);
  // Config is a one-shot snapshot. Remount it to observe each new kernel reply.
  await page.getByRole('tab', { name: 'Procs', exact: true }).click();
  await page.getByRole('tab', { name: 'Config', exact: true }).click();
  const read = () => page.locator('.ktable tbody tr').evaluateAll(rows => Object.fromEntries(rows.flatMap(row => {
    const cells = row.querySelectorAll('td'), name = cells[0]?.textContent ?? '';
    // Rows are `kandelo.memory_group.<id>.<section>.<counter>`, one block
    // per live group; the desktop's display group is the only one here.
    return cells.length === 2 && name.startsWith('kandelo.memory_group.')
      ? [[name.slice(21).replace(/^\d+\./, ''), cells[1].textContent ?? '']] : [];
  })));
  await expect.poll(async () => Number((await read())['backing.maximumBytes']), { timeout: 30_000 }).toBe(512 * 1024 * 1024);
  return read();
}
async function footCount(page: Page, count: number) {
  await setInternalsOpen(page, true); await page.getByRole('tab', { name: 'Procs', exact: true }).click();
  await expect.poll(async () => page.locator('.ktable tbody tr').evaluateAll(rows => {
    const items = rows.flatMap(row => { const cells = row.querySelectorAll('td'); return cells.length === 5 ? [{ pid: Number(cells[0].textContent?.match(/\d+/)?.[0]), command: cells[4].textContent ?? '' }] : []; });
    return { init: items.some(x => x.pid === 1), foot: items.filter(x => /^(?:\/\S*\/)?foot(?:\s|$)/.test(x.command)).length };
  }), { timeout: 60_000 }).toEqual({ init: true, foot: count });
  if (count) await graphics(page);
}
async function proof(page: Page, value: string, prefix = '') {
  await typePhysicalText(page, `${prefix}echo ${value} > /tmp/lifecycle-proof\n`, { delay: 15 });
  await setInternalsOpen(page, true); await page.getByRole('tab', { name: 'VFS', exact: true }).click();
  await page.getByRole('button', { name: '/', exact: true }).click();
  const row = (text: string) => page.locator('.ktable tbody tr').filter({ has: page.getByRole('cell', { name: text, exact: true }) }).first();
  await row('tmp/').click();
  await expect.poll(async () => {
    const close = page.getByRole('button', { name: 'close', exact: true }); if (await close.isVisible()) await close.click();
    await page.getByRole('button', { name: 'refresh', exact: true }).click();
    if (!await row('lifecycle-proof').isVisible()) return null;
    await row('lifecycle-proof').click(); await expect(page.locator('pre')).toBeVisible();
    return page.locator('pre').textContent();
  }, { timeout: 30_000 }).toBe(value + '\n').catch(async (error: unknown) => {
    // A line that arrived altered leaves a file of another name (slice 7
    // Task 3e: Foot's key repeat made /tmp/lifecyyycle-proof); keep the
    // listing so a failure says which.
    const names = await page.locator('.ktable tbody tr td:first-child').allInnerTexts().catch(() => []);
    await test.info().attach('tmp-listing.txt', { body: names.join('\n'), contentType: 'text/plain' });
    throw error;
  });
  await graphics(page);
}

test('desktops survive twelve same-page replacements and exact guest retirement', async ({ page, browserName }, info) => {
  test.setTimeout(1_200_000);
  const failures: string[] = [], samples: unknown[] = [], cancellations: string[] = [];
  let latest: Record<string, unknown> = {};
  const cage = new CageSession(page, info);
  page.on('pageerror', e => failures.push(e.stack || e.message));
  page.on('console', m => { if (m.text().startsWith('[kernel-worker] grouped fork cancelled:') && cancellations.length < 200) cancellations.push(m.text()); if (m.type() === 'error' || /release acknowledgement timed out|retirement wake failed|incomplete graceful generation detach|graceful kernel-worker detach timed out|destroy drain timed out with woken process|force-terminating|terminated the kernel worker realm|kernel-worker realm termination failed/.test(m.text())) failures.push(m.text()); });
  await installBrowserMemoryBoundaryProbe(page);
  const save = () => writeFileSync(info.outputPath('lifecycle.json'), JSON.stringify({ engine: browserName, samples, latest, cancellations, failures, scope: 'One persistent page/context, normal shell profiles, no reload or forced GC. Alternating live-machine replacement and guest compositor exit. Not OS footprint evidence.' }, null, 2));
  try {
    await gotoMachine(page, 'cage', { search: { memoryProfile: 'constrained' } });
    const realm = await memoryBoundaryRealmId(page);
    for (let cycle = 0; cycle < 12; cycle++) {
      const profile = ['cage', 'sway', 'sway-sfwbar'][cycle % 3];
      if (cycle) {
        const previous = new URL(page.url()).searchParams.get('computer');
        await configureNewComputer(page, profile, `Desktop lifecycle ${cycle}`);
        await page.getByRole('button', { name: 'Create and boot', exact: true }).click();
        await expect.poll(() => new URL(page.url()).searchParams.get('computer'), { timeout: 180_000 }).not.toBe(previous);
        await expect.poll(async () => (await currentComputerMetadata(page)).profileId, { timeout: 180_000 }).toBe(profile);
        await expect(page.locator('.kmprogress-card')).toHaveCount(0, { timeout: 180_000 });
      }
      await waitForMachineBootInput(page); await footCount(page, 1);
      await expect(canvas(page)).toBeVisible();
      if (profile !== 'cage') await rightmostPrompt(page, 1, 120_000);
      else await cage.waitForPrompt();
      await proof(page, `cycle-${cycle}`);
      if (profile !== 'cage') for (let reopen = 0; reopen < 3; reopen++) {
        await page.keyboard.press('Alt+Enter'); await footCount(page, 2);
        await rightmostPrompt(page, 2, 120_000);
        await proof(page, `cycle-${cycle}-reopen-${reopen}`);
        await page.keyboard.press('Control+d'); await footCount(page, 1);
        await rightmostPrompt(page, 1, 120_000);
      }
      const before = await group(page); latest = { cycle, profile, before }; save();
      expect(Number(before['backing.quarantinedReplicas'])).toBe(0);
      expect(Number(before['backing.allocatedBytes'])).toBeLessThanOrEqual(Number(before['backing.maximumBytes']));
      if (browserName === 'webkit') expect(Number(before['backing.physicalExtentBytes'])).toBe(512 * 1024 * 1024);
      let after;
      if (cycle % 2) {
        await graphics(page); await typePhysicalText(page, profile === 'cage' ? 'exit\n' : 'swaymsg exit\n', { delay: 40 });
        await expect.poll(async () => Number(await page.locator('.kmachine-primary .kmodeset-surface').getAttribute('data-kms-owner-pid')), { timeout: 60_000 }).toBe(0);
        await footCount(page, 0);
        // One image stays: syslogd, which init starts in the machine's group
        // at boot. Before the desktops became kgpu display machines the
        // login shell that ran the compositor stayed too (two images); now
        // the compositor replaces that shell (exec) and the shell after it
        // is ordinary (slice 7 Task 3e, U2: .context/s7t3e/u2/).
        await expect.poll(async () => { after = await group(page); latest.after = after; save(); return { objects: Number(after['backing.sharedObjects']), observers: Number(after['backing.nativeObservers']), quarantined: Number(after['backing.quarantinedReplicas']), images: Number(after['backing.images']), processes: Number(after['admission.processes']) }; }, { timeout: 60_000 }).toEqual({ objects: 0, observers: 0, quarantined: 0, images: 1, processes: 1 });
      }
      expect(await memoryBoundaryRealmId(page)).toBe(realm);
      expect(await memoryBoundaryFailures(page)).toEqual([]); expect(failures).toEqual([]);
      samples.push({ cycle, profile, computer: new URL(page.url()).searchParams.get('computer'), before, after }); save();
    }
    expect(samples).toHaveLength(12);
  } finally {
    save();
    await page.screenshot({ path: info.outputPath('last.png'), timeout: 5000 }).catch(() => {});
    if (samples.length !== 12) {
      latest.processes = await cage.processes().catch(error => ({ error: String(error) }));
      await page.screenshot({ path: info.outputPath('failed-processes.png'), timeout: 5000 }).catch(() => {});
      await page.getByRole('tab', { name: 'Syslog', exact: true }).click().catch(() => {});
      latest.syslog = await page.locator('.ksys-line').allInnerTexts().catch(() => []);
      save();
    }
  }
});

test('Sway sustains 120 terminal fork/exec/resize/input/close cycles in one group', async ({ page, browserName }, info) => {
  test.setTimeout(3_600_000);
  const failures: string[] = [], samples: Array<Record<string, unknown>> = [];
  let initialSnapshot: Record<string, string> | undefined, latest: Record<string, string> | undefined;
  page.on('pageerror', e => failures.push(e.stack || e.message));
  page.on('console', m => { if (m.type() === 'error' || /release acknowledgement timed out|retirement wake failed|incomplete graceful generation detach|graceful kernel-worker detach timed out|destroy drain timed out with woken process|force-terminating|terminated the kernel worker realm|kernel-worker realm termination failed/.test(m.text())) failures.push(m.text()); });
  await installBrowserMemoryBoundaryProbe(page);
  const save = () => writeFileSync(info.outputPath('soak.json'), JSON.stringify({ engine: browserName, samples, initial: initialSnapshot, latest, failures, scope: '120 cycles, one Sway process group in one persistent page, no reload, forced GC or runtime tracing. Visible UI inspection, real guest IPC and physical input.' }, null, 2));
  try {
    await gotoMachine(page, 'sway', { search: { memoryProfile: 'constrained' } });
    await waitForMachineBootInput(page); await footCount(page, 1);
    await rightmostPrompt(page, 1, 120_000);
    const realm = await memoryBoundaryRealmId(page); const initial = await group(page); initialSnapshot = initial;
    await graphics(page);
    for (let cycle = 0; cycle < 120; cycle++) {
      await page.keyboard.press('Alt+Enter'); await footCount(page, 2);
      await rightmostPrompt(page, 2, 120_000);
      await proof(page, `cycle-${cycle}-tiled`, 'swaymsg -t get_tree > /tmp/lifecycle-tree && ');
      await page.keyboard.press('Alt+Shift+Digit2'); await page.keyboard.press('Alt+Digit2');
      await rightmostPrompt(page, 1, 120_000, 2);
      await proof(page, `cycle-${cycle}-workspace`);
      await page.keyboard.press('Alt+Shift+Digit1'); await page.keyboard.press('Alt+Digit1');
      await rightmostPrompt(page, 2, 120_000, 1);
      await proof(page, `cycle-${cycle}-retiled`, 'swaymsg -t get_tree > /tmp/lifecycle-tree && ');
      await page.keyboard.press('Control+d'); await footCount(page, 1);
      await rightmostPrompt(page, 1, 120_000);
      let retired: Record<string, string> = {};
      await expect.poll(async () => {
        retired = await group(page); latest = retired; save();
        return { images: retired['backing.images'], tasks: retired['admission.tasks'], quarantine: retired['backing.quarantinedReplicas'], drains: retired['backing.pendingWaitDrains'] };
      }, { timeout: 60_000 }).toEqual({ images: initial['backing.images'], tasks: initial['admission.tasks'], quarantine: '0', drains: '0' });
      expect(retired['admission.group']).toBe(initial['admission.group']);
      expect(Number(retired['backing.allocatedBytes'])).toBeLessThanOrEqual(Number(initial['backing.allocatedBytes']) + 64 * 65536);
      expect(Number(retired['backing.sharedObjects'])).toBeLessThanOrEqual(Number(initial['backing.sharedObjects']) + 2);
      if (browserName === 'webkit') expect(Number(retired['backing.physicalExtentBytes'])).toBe(512 * 1024 * 1024);
      expect(await memoryBoundaryRealmId(page)).toBe(realm); expect(await memoryBoundaryFailures(page)).toEqual([]); expect(failures).toEqual([]);
      samples.push({ cycle, at: new Date().toISOString(), retired }); save(); await graphics(page);
    }
    await typePhysicalText(page, 'swaymsg exit\n', { delay: 40 });
    await expect.poll(async () => Number(await page.locator('.kmachine-primary .kmodeset-surface').getAttribute('data-kms-owner-pid')), { timeout: 60_000 }).toBe(0);
    await footCount(page, 0);
    // syslogd alone stays in the group (see the replacement test above).
    await expect.poll(async () => { const ended = await group(page); return { objects: ended['backing.sharedObjects'], images: ended['backing.images'], observers: ended['backing.nativeObservers'], processes: ended['admission.processes'] }; }, { timeout: 60_000 }).toEqual({ objects: '0', images: '1', observers: '0', processes: '1' });
    expect(samples).toHaveLength(120); expect(failures).toEqual([]);
  } finally { save(); await page.screenshot({ path: info.outputPath('last.png'), timeout: 5000 }).catch(() => {}); }
});

// Repeated live desktop replacement (Rust GPU slice 7 Task 12, from the
// design constraint "repeated live desktop replacement can time out
// there"): Sway, Cage, Sway with SFWBar and an ordinary shell computer
// replace one another in one persistent page, for
// KANDELO_DESKTOP_REPLACEMENT_CYCLES cycles (the slice runs 10). Each
// machine proves input reached its shell. Each replacement's time is
// recorded, so a time-out or blank page names the step that met it.
// Opt-in, because ten cycles are forty boots.
const replacementCycles = Number(process.env.KANDELO_DESKTOP_REPLACEMENT_CYCLES ?? 0);
test('desktops survive repeated live replacement: Sway, Cage, Sway with SFWBar, shell', async ({ page, browserName }, info) => {
  test.skip(!(replacementCycles > 0), 'set KANDELO_DESKTOP_REPLACEMENT_CYCLES to the number of cycles');
  test.setTimeout(replacementCycles * 4 * 480_000);
  const failures: string[] = [], steps: Array<Record<string, unknown>> = [];
  page.on('pageerror', e => failures.push(e.stack || e.message));
  page.on('console', m => { if (m.type() === 'error' || /release acknowledgement timed out|retirement wake failed|incomplete graceful generation detach|graceful kernel-worker detach timed out|destroy drain timed out with woken process|force-terminating|terminated the kernel worker realm|kernel-worker realm termination failed/.test(m.text())) failures.push(m.text()); });
  await installBrowserMemoryBoundaryProbe(page);
  const save = () => writeFileSync(info.outputPath('replacement.json'), JSON.stringify({ engine: browserName, cycles: replacementCycles, steps, failures, scope: 'One persistent page/context, normal profiles, live replacement through the Library, no reload or forced GC. Times include boot and the input proof.' }, null, 2));
  const profiles = ['sway', 'cage', 'sway-sfwbar', 'shell'] as const;
  let step: Record<string, unknown> = {};
  try {
    const started = Date.now();
    await gotoMachine(page, 'sway', { search: { memoryProfile: 'constrained' } });
    const realm = await memoryBoundaryRealmId(page);
    for (let cycle = 0; cycle < replacementCycles; cycle++) {
      for (const [index, profile] of profiles.entries()) {
        const begun = cycle === 0 && index === 0 ? started : Date.now();
        step = { cycle, profile, begun: new Date(begun).toISOString() };
        if (cycle || index) {
          const previous = new URL(page.url()).searchParams.get('computer');
          await configureNewComputer(page, profile, `Replacement ${cycle}.${index}`);
          await page.getByRole('button', { name: 'Create and boot', exact: true }).click();
          await expect.poll(() => new URL(page.url()).searchParams.get('computer'), { timeout: 180_000 }).not.toBe(previous);
          await expect.poll(async () => (await currentComputerMetadata(page)).profileId, { timeout: 180_000 }).toBe(profile);
          await expect(page.locator('.kmprogress-card')).toHaveCount(0, { timeout: 180_000 });
        }
        await waitForMachineBootInput(page);
        step.booted = Date.now() - begun;
        const value = `replacement-${cycle}-${index}`;
        if (profile === 'shell') {
          await setInternalsOpen(page, false);
          await runTerminalCommand(page, `printf '%s\\n' ${value}`, value);
        } else {
          await footCount(page, 1);
          await expect(canvas(page)).toBeVisible();
          if (profile === 'cage') {
            await new CageSession(page, info).waitForPrompt();
            await proof(page, value);
          } else {
            await rightmostPrompt(page, 1, 120_000);
            await proof(page, value);
          }
        }
        step.proved = Date.now() - begun;
        expect(await memoryBoundaryRealmId(page)).toBe(realm);
        expect(await memoryBoundaryFailures(page)).toEqual([]); expect(failures).toEqual([]);
        steps.push(step); save();
      }
    }
    expect(steps).toHaveLength(replacementCycles * profiles.length);
  } finally {
    if (steps.at(-1) !== step) steps.push({ ...step, failed: true, after: Date.now() - Date.parse(String(step.begun)) });
    save();
    await page.screenshot({ path: info.outputPath('last.png'), timeout: 5000 }).catch(() => {});
  }
});
