import { footFrame } from "./support/labwc-frame";
import { cageShellTextColumns } from "./support/cage-shell-frame";
import { typePhysicalText } from "./support/physical-typing";
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoMachine, gotoMachineOrSkip, previewFrame } from "./support/kandelo-machine";
import { installBrowserMemoryBoundaryProbe, memoryBoundaryFailures, memoryBoundaryRealmId } from "./support/browser-memory-boundary";
import { QUAKE_ZIP_URL } from "../../../web-libs/kandelo-session/src/demo-guides";
import { expectRunningMachineAudio } from "./support/machine-audio";
import { configureNewComputer, currentComputerMetadata } from "./support/computer-library";
import { gpuWorkerSnapshot, installGpuWorkerProbe, nestedListed, realmGpuWorkers } from "./support/gpu-worker-probe";

async function launch(page: Page, title: string, profile: string): Promise<void> {
  // Why: mouse-tested compositors retain pointer capture. Release it through
  // the normal Escape path so dock clicks reach Library, keeping the guest
  // alive for the next machine's teardown check.
  if (await page.evaluate(() => document.pointerLockElement !== null)) {
    await page.keyboard.press("Escape");
    await expect.poll(() => page.evaluate(() => document.pointerLockElement === null)).toBe(true);
  }
  const previousId = new URL(page.url()).searchParams.get("computer");
  await configureNewComputer(page, profile);
  await page.getByLabel("Computer name", { exact: true }).fill(title);
  await page.getByRole("button", { name: "Create and boot", exact: true }).click();
  // Observe this boot before accepting a URL or status from the old machine.
  // Desktop profiles are normal shell computers with the same storage policy.
  await expect(page.locator(".kmprogress-overlay")).toBeVisible({ timeout: 30_000 });
  await expect.poll(() => {
    const id = new URL(page.url()).searchParams.get("computer");
    return id !== previousId && /^[0-9a-f-]{36}$/.test(id ?? "");
  }, { timeout: 240_000 }).toBe(true);
  await expect.poll(async () => (await currentComputerMetadata(page)).profileId, { timeout: 240_000 }).toBe(profile);
  expect(new URL(page.url()).searchParams.get("memoryProfile")).toBe("constrained");
  await expect(page.locator(".kmprogress-card")).toHaveCount(0, { timeout: 240_000 });
}

async function expectGameFrame(page: Page): Promise<void> {
  const canvas = page.locator("canvas.kframebuffer-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 180_000 });
  await expect(page.locator('[data-audio-active="true"]')).toHaveCount(1, { timeout: 180_000 });
  await expectRunningMachineAudio(page);
  await expect.poll(() => canvas.evaluate((el: HTMLCanvasElement) => {
    const bytes = el.getContext("2d")!.getImageData(0, 0, el.width, el.height).data;
    const colors = new Set<number>();
    for (let i = 0; i < bytes.length; i += 4) {
      colors.add((bytes[i] << 16) | (bytes[i + 1] << 8) | bytes[i + 2]);
      if (colors.size > 8) break;
    }
    return colors.size;
  }), { timeout: 180_000 }).toBeGreaterThan(8);
}

async function leaveDetachedTmuxSession(page: Page, cycle: number): Promise<void> {
  const screen = () => page.locator(".xterm-rows:visible").textContent();
  const input = page.locator(".xterm-helper-textarea:visible");
  const command = async (text: string) => {
    await input.focus();
    await page.keyboard.type(text);
    await page.keyboard.press("Enter");
  };
  await expect.poll(screen, { timeout: 120_000 }).toMatch(/maker@[^:\s]+:[^\r\n]*\$/);
  await command("tmux new-session -s memory");
  await expect.poll(screen, { timeout: 30_000 }).toContain("[memory]");
  await command(`printf 'TMUX_%s\\n' 'MEMORY_LEFT_${cycle}'`);
  await expect.poll(screen, { timeout: 20_000 }).toContain(`TMUX_MEMORY_LEFT_${cycle}`);
  await page.keyboard.press("Control+b");
  await page.keyboard.type("%");
  await command(`printf 'TMUX_%s\\n' 'MEMORY_RIGHT_${cycle}'`);
  await expect.poll(screen, { timeout: 20_000 }).toContain(`TMUX_MEMORY_RIGHT_${cycle}`);
  await page.keyboard.press("Control+b");
  await page.keyboard.type("d");
  await expect.poll(screen, { timeout: 10_000 }).toContain("[detached (from session memory)]");
  // Leave the real server and both pane shells alive. Switching machines
  // must release them through normal host teardown in this same page realm.
}

test("@slow games, Freeciv, LÖVE, cage, sway, SFWBar, DOS, tmux and WordPress survive repeated constrained-budget switches", async ({ page }, info) => {
  const cycles = 4;
  const startupBudgetMs = 5 * 60_000;
  const cycleBudgetMs = 9 * 60_000;
  // Reserve time for startup and bound each complete switch cycle. Each activity also has
  // its own deadline so a stalled service fails at the affected step.
  test.setTimeout(startupBudgetMs + cycles * cycleBudgetMs);
  const required = process.env.KANDELO_MEMORY_SWITCH_REQUIRED === "1";
  // This follows the same external-data boundary as the Quake demo spec.
  const archive = await fetch(QUAKE_ZIP_URL, { method: "HEAD" }).catch(() => null);
  if (required) expect(archive?.ok, "required Quake shareware mirror unavailable").toBe(true);
  test.skip(!archive?.ok, "Quake shareware mirror unavailable");

  await installBrowserMemoryBoundaryProbe(page);
  await installGpuWorkerProbe(page);
  const runtimeFailures: string[] = [];
  page.on("pageerror", error => runtimeFailures.push(error.message));
  page.on("console", message => {
    // Why: containment can finish teardown while leaving shared audio unsafe.
    // A later non-audio machine must not hide that missing retirement fence.
    const failedRelease = /release acknowledgement timed out|retirement wake failed|incomplete graceful generation detach|graceful kernel-worker detach timed out|destroy drain timed out with woken process|force-terminating|terminated the kernel worker realm|kernel-worker realm termination failed/;
    if (message.type() === "error" || failedRelease.test(message.text())) {
      runtimeFailures.push(message.text());
    }
  });
  const navigate = required ? gotoMachine : gotoMachineOrSkip;
  await navigate(page, "doom", { search: { memoryProfile: "constrained" } });
  expect(new URL(page.url()).searchParams.get("memoryProfile")).toBe("constrained");
  await expectGameFrame(page);
  // A new page, context, or crash-triggered reload would hide accumulation.
  // Install this after the initial boot's service-worker takeover completes.
  // history.pushState also emits framenavigated, and timeOrigin precision can
  // vary. This document token changes on a real navigation or crash reload.
  const realmId = await memoryBoundaryRealmId(page);
  const runCycle = async (cycle: number) => {
    if (cycle > 0) await launch(page, "fbDOOM", "doom");
    await expectGameFrame(page);
    await launch(page, "Quake (software)", "quake");
    await expectGameFrame(page);
    await launch(page, "Freeciv", "freeciv");
    await expect(page.locator(".kmodeset-canvas")).toBeVisible({ timeout: 180_000 });
    await expect(page.locator('[data-audio-active="true"]')).toHaveCount(1, { timeout: 180_000 });
    await expectRunningMachineAudio(page, 60_000);
    await expect.poll(async () => Number(await page.locator(".kmodeset-surface").getAttribute("data-kms-present-count")),
      { timeout: 180_000 }).toBeGreaterThan(0);
    // Freeciv's computer is a kgpu display machine (Rust GPU slice 6
    // ruling H3): the GPU worker's presenter draws it, so the surface
    // controls name kgpu where they named the kernel worker's webgl2-gl.
    await expect.poll(() => page.locator(".kdemo-surface-controls").allTextContents()
      .then(text => text.join(" ")), { timeout: 180_000 }).toMatch(/·\s*kgpu\b/i);
    // Its kernel realm made one GPU worker and has not terminated it, as
    // the probe sees on every engine; the checks after the switch below
    // could therefore fail.
    const during = await gpuWorkerSnapshot(page);
    const freecivRealms = during.liveRealms.filter(id => (during.realms[id]?.created ?? 0) > 0);
    expect(freecivRealms.length, JSON.stringify(during)).toBe(1);
    expect(realmGpuWorkers(during), JSON.stringify(during)).toBe(1);
    const listing = nestedListed(info.project.name);
    if (listing) expect(during.listed, JSON.stringify(during)).toBe(1);
    const freecivPresents = Number(await page.locator(".kmodeset-surface").getAttribute("data-kms-present-count"));
    await launch(page, "LÖVE games", "love");
    // ruling H12, Review focus 3: the switch retired Freeciv's GPU worker
    // and so its WebGL 2 context. The host terminated it (its realm
    // reported created == terminated), then the realm itself ended; where
    // the engine lists nested workers (Chromium, Firefox) the GPU worker is
    // gone from the list as well. On WebKit the worker's own end is
    // inferred from those two facts (gpu-worker-probe.ts).
    await expect.poll(async () => {
      const after = await gpuWorkerSnapshot(page);
      return {
        reports: freecivRealms.map(id => after.realms[id]),
        realmLive: freecivRealms.some(id => after.liveRealms.includes(id)),
        listed: listing ? after.listed : 0,
      };
    }, { timeout: 60_000 }).toEqual({ reports: [{ created: 1, terminated: 1 }], realmLive: false, listed: 0 });
    const evidence = listing
      ? `listed 1 -> 0; realm created 1, terminated 1, then ended`
      : `nested workers not listed on this engine; realm created 1, terminated 1, then ended; the worker's end is inferred`;
    const record = `cycle ${cycle}: Freeciv presents ${freecivPresents}; GPU worker retired at the switch (${evidence})`;
    info.annotations.push({ type: "kgpu-retirement", description: record });
    console.log(`[memory-switch] ${info.project.name} ${record}`);
    const loveCanvas = page.locator(".kmachine-primary-slot:not(.is-hidden) canvas").first();
    await expect(loveCanvas).toBeVisible({ timeout: 180_000 });
    await expect(page.locator('[data-audio-active="true"]')).toHaveCount(1, { timeout: 180_000 });
    await expectRunningMachineAudio(page, 60_000);
    const loveFlips = () => page.locator("body").innerText().then(text =>
      Number(text.match(/(\d+)\s*flips\s*·/i)?.[1] ?? -1));
    const initialFlips = await loveFlips();
    await expect.poll(loveFlips, { timeout: 60_000 }).toBeGreaterThan(initialFlips + 5);
    // J12 (slice 7 Task 7): LÖVE's computer is a kgpu display machine too;
    // the renderer label is kgpu where it was the kernel worker's
    // webgl2-gl, and its realm made one GPU worker.
    await expect.poll(() => page.locator(".kdemo-surface-controls").allTextContents()
      .then(text => text.join(" ")), { timeout: 180_000 }).toMatch(/·\s*kgpu\b/i);
    const loveDuring = await gpuWorkerSnapshot(page);
    const loveRealms = loveDuring.liveRealms.filter(id => (loveDuring.realms[id]?.created ?? 0) > 0);
    expect(loveRealms.length, JSON.stringify(loveDuring)).toBe(1);
    expect(loveDuring.realms[loveRealms[0]!], JSON.stringify(loveDuring)).toEqual({ created: 1, terminated: 0 });
    await launch(page, "Cage kiosk", "cage");
    // The switch retired LÖVE's GPU worker, as it did Freeciv's above.
    await expect.poll(async () => {
      const after = await gpuWorkerSnapshot(page);
      return {
        reports: loveRealms.map(id => after.realms[id]),
        realmLive: loveRealms.some(id => after.liveRealms.includes(id)),
      };
    }, { timeout: 60_000 }).toEqual({ reports: [{ created: 1, terminated: 1 }], realmLive: false });
    const cageCanvas = page.locator(".kmachine-primary-slot:not(.is-hidden) canvas").first();
    await expect(cageCanvas).toBeVisible({ timeout: 180_000 });
    // J12 (slice 7 Task 3): the renderer label is kgpu, the GPU worker's presenter, where it was webgl2-gl, the kernel worker's.
    await expect.poll(() => page.locator(".kdemo-surface-controls").allTextContents()
      .then(text => text.join(" ")), { timeout: 180_000 }).toMatch(/\bkgpu\b/i);
    // PNG size depends on the guest mode and encoder. The shell-pixel check
    // below proves content even when a valid modest display compresses well.
    const cageMode = (await page.locator(".kdemo-surface-controls").allTextContents())
      .join(" ").match(/(\d+)×(\d+)/)!;
    await expect.poll(async () => cageShellTextColumns(page, await cageCanvas.screenshot(),
      { width: Number(cageMode[1]), height: Number(cageMode[2]) }),
    { timeout: 120_000 }).toBeGreaterThan(24);
    await expect(page.getByRole("complementary", { name: "Download status" }))
      .toBeHidden({ timeout: 60_000 });
    // Why: this step only types. Clicking captures the pointer and routes the
    // following Library click back to Cage's canvas instead of the dock.
    await cageCanvas.focus();
    await expect(cageCanvas).toBeFocused();
    const beforeInput = await cageCanvas.screenshot();
    await typePhysicalText(page, `printf 'CAGE_MEMORY_${cycle}\\n'\n`, { delay: 20 });
    await expect.poll(async () => (await cageCanvas.screenshot()).equals(beforeInput),
      { timeout: 60_000 }).toBe(false);
    // Leave the compositor and terminal alive. The next launch must retire
    // their pending flips, GL context, imported buffers and process memories.
    await launch(page, "Sway tiling desktop", "sway");
    const swayCanvas = page.locator(".kmachine-primary-slot:not(.is-hidden) canvas").first();
    await expect(swayCanvas).toBeVisible({ timeout: 180_000 });
    // J12 (slice 7 Task 3): the renderer label is kgpu, the GPU worker's presenter, where it was webgl2-gl, the kernel worker's.
    await expect.poll(() => page.locator(".kdemo-surface-controls").allTextContents()
      .then(text => text.join(" ")), { timeout: 180_000 }).toMatch(/\bkgpu\b/i);
    // Wait for the actual foot tile, rather than accepting sway's wallpaper
    // before its client loads. The full sway consumer spec checks tiling,
    // input and bar behavior; here the live session must survive teardown.
    await expect.poll(async () => {
      const png = await swayCanvas.screenshot();
      return page.evaluate(async encoded => {
        const bytes = Uint8Array.from(atob(encoded), c => c.charCodeAt(0));
        const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
        const surface = new OffscreenCanvas(bitmap.width, bitmap.height);
        const context = surface.getContext("2d")!;
        context.drawImage(bitmap, 0, 0);
        const { data } = context.getImageData(Math.floor(bitmap.width / 4),
          Math.floor(bitmap.height / 4), Math.floor(bitmap.width / 2), Math.floor(bitmap.height / 2));
        bitmap.close();
        const mean = [0, 0, 0];
        for (let i = 0; i < data.length; i += 4) {
          for (let channel = 0; channel < 3; channel++) mean[channel] += data[i + channel];
        }
        const [r, g, b] = mean.map(value => value / (data.length / 4));
        return r > 20 && r < 60 && Math.abs(r - g) < 8 && Math.abs(r - b) < 8;
      }, png.toString("base64"));
    }, { timeout: 180_000 }).toBe(true);
    // Leave sway, foot and the status-command/bar children alive too, so the
    // next switch must retire the whole session in the same browser realm.
    await launch(page, "Sway with SFWBar", "sway-sfwbar");
    await expect(page.locator(".kmachine-primary-slot:not(.is-hidden) canvas").first())
      .toBeVisible({ timeout: 180_000 });
    // J12 (slice 7 Task 3): the renderer label is kgpu, the GPU worker's presenter, where it was webgl2-gl, the kernel worker's.
    await expect.poll(() => page.locator(".kdemo-surface-controls").allTextContents()
      .then(text => text.join(" ")), { timeout: 180_000 }).toMatch(/\bkgpu\b/i);
    await expect.poll(async () => {
      const frame = await footFrame(page);
      return frame.foot !== null;
    }, { timeout: 180_000 }).toBe(true);
    const floating = await footFrame(page);
    const floatingBox = (await page.locator(".kmachine-primary-slot:not(.is-hidden) canvas").first().boundingBox())!;
    await page.mouse.click(
      floatingBox.x + (floating.foot!.x + floating.foot!.width / 2) * floatingBox.width / floating.width,
      floatingBox.y + (floating.foot!.y + floating.foot!.height / 2) * floatingBox.height / floating.height,
    );
    // Only execution in the real terminal paints the ANSI red background;
    // echoing the typed command or a blinking cursor cannot satisfy this.
    await typePhysicalText(page, `printf '\\033[48;2;220;30;30mSFWBAR_MEMORY_${cycle}\\033[0m\\n'\n`, { delay: 20 });
    await expect.poll(async () => {
      const frame = await footFrame(page);
      return frame.ink > 200 && frame.red > 200;
    }, { timeout: 60_000 }).toBe(true);
    // Retire the live compositor, GTK panel and real terminal as well.
    // Keep all cycles in this same page realm and the existing memory budget.
    await launch(page, "Bare shell", "shell");
    await leaveDetachedTmuxSession(page, cycle);
    // Leave DOSBox's real framebuffer/audio owner alongside detached tmux.
    // Switching computers must retire both through the ordinary host path.
    await page.locator(".xterm-helper-textarea:visible").focus();
    await page.keyboard.type("dos-play keen1");
    await page.keyboard.press("Enter");
    await expectGameFrame(page);
    await launch(page, "WordPress MariaDB", "wordpress-mariadb");
    await expect(previewFrame(page, "WordPress MariaDB").locator("body"))
      .toContainText(/Hello world/i, { timeout: 240_000 });
    // PHP-FPM can answer with its first child before the static pool finishes
    // forking. Keep the site alive through that remaining startup interval.
    await page.waitForTimeout(3_000);
    await expect(previewFrame(page, "WordPress MariaDB").locator("body"))
      .toContainText(/Hello world/i);
    expect(await memoryBoundaryFailures(page)).toEqual([]);
    expect(runtimeFailures).toEqual([]);
    expect(await memoryBoundaryRealmId(page),
      "demo switching must preserve the original browser realm").toBe(realmId);
  };
  for (let cycle = 0; cycle < cycles; cycle++) {
    await test.step(`Switch cycle ${cycle + 1}`, () => runCycle(cycle), { timeout: cycleBudgetMs });
  }
});
