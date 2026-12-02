import { expect, type Page } from "../playwright-test";
import { resolve } from "node:path";
import { test } from "./support/persistent-page";
import { machineUrl, previewFrame } from "./support/kandelo-machine";
import { currentComputerMetadata } from "./support/computer-library";
import { runTerminalCommand } from "./support/terminal-command";
import { KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE } from "../../../web-libs/kandelo-session/src/kgpu-display";

test.use({ actionTimeout: 30_000 });

async function ready(page: Page) {
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 120_000 }).toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);
}

async function startNodeRepl(page: Page, title = "Node.js") {
  // The Node workspace opens a shell with its tools prepared. Start a real
  // child before checking activity replacement or preservation.
  await page.getByRole("tab", { name: title, exact: true }).click();
  const terminal = page.locator(".kshell-host:visible");
  await expect(terminal.locator(".xterm-rows"))
    .toContainText(/maker@[^:\s]+:[^\r\n]*\$\s*$/, { timeout: 120_000 });
  await terminal.locator(".xterm-helper-textarea").focus();
  await page.keyboard.insertText("exec node");
  await page.keyboard.press("Enter");
  await page.getByRole("tab", { name: "TTY1", exact: true }).click();
  await expect.poll(async () => (await runTerminalCommand(page, "ps -A")).output, { timeout: 60_000 })
    .toMatch(/\bnode\b/);
}

test("dock launches and replaces local activities without signalling or changing the saved computer", async ({ page }, testInfo) => {
  test.setTimeout(360_000);
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  let signallingRequests = 0;
  // Match the API endpoint; blocking peer-signalling.ts prevents the app loading.
  await page.route(url => /\/(?:__kandelo_signalling|signalling\/piplet\.php)$/.test(url.pathname), async route => {
    signallingRequests++;
    await route.abort();
  });
  await page.goto(await machineUrl(page, "shell"));
  await ready(page);
  const originalUrl = page.url();
  const originalMetadata = await currentComputerMetadata(page);
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  const panel = page.getByRole("region", { name: "Installed activities" });
  await expect(panel.getByRole("button", { name: "Apps & Tools", exact: true })).toHaveAttribute("aria-pressed", "true");
  await expect(panel.locator('[data-image-activity="doom"]')).toBeVisible();
  const rows = panel.getByRole("list", { name: "Apps & Tools", exact: true }).getByRole("listitem");
  const bounds = await rows.evaluateAll(elements => elements.slice(0, 2).map(element => {
    const rect = element.getBoundingClientRect();
    return { x: rect.x, y: rect.y, height: rect.height };
  }));
  expect(bounds).toHaveLength(2);
  expect(bounds[1].y).toBeGreaterThanOrEqual(bounds[0].y + bounds[0].height - 1);
  expect(Math.abs(bounds[1].x - bounds[0].x)).toBeLessThan(1);
  await expect(panel.getByRole("button", { name: "All", exact: true })).toHaveCount(0);
  await expect(panel.getByRole("button", { name: "Set up a network session", exact: true })).toHaveCount(0);
  await page.screenshot({ path: resolve(import.meta.dirname, `../../../.scratch/compact-activities-${testInfo.project.name}.png`) });
  await panel.getByLabel("Find activities", { exact: true }).fill("no such app");
  await expect(panel).toContainText("No activities match.");
  await panel.getByLabel("Find activities", { exact: true }).fill("");
  await expect(panel.getByRole("button", { name: "Group activities", exact: true })).toHaveCount(0);
  await expect(panel.locator('[data-local-activity="termchat/chat"]')).toBeVisible();
  await panel.getByLabel("Find activities", { exact: true }).fill("Terminal chat");
  await expect(panel.getByRole("listitem")).toHaveCount(1);
  await panel.getByRole("button", { name: "Network...", exact: true }).click();
  const network = page.getByRole("dialog", { name: "Network session", exact: true });
  await expect(network.getByRole("form", { name: "Host activity" }).getByLabel("Activity", { exact: true })).toHaveValue("termchat/chat");
  await expect(panel).toBeVisible();
  await network.getByRole("button", { name: "Close", exact: true }).click();
  await page.setViewportSize({ width: 390, height: 844 });
  expect(await panel.evaluate(element => element.scrollWidth <= element.clientWidth)).toBe(true);
  await page.screenshot({ path: resolve(import.meta.dirname, `../../../.scratch/compact-activities-mobile-${testInfo.project.name}.png`) });
  await page.setViewportSize({ width: 1280, height: 900 });
  await expect(panel.getByRole("button", { name: "Start locally", exact: true })).toHaveCount(0);
  await panel.getByRole("button", { name: "Apps & Tools", exact: true }).click();
  await panel.getByLabel("Find activities", { exact: true }).fill("node");
  const node = panel.locator('[data-image-activity="node"]');
  const title = await node.locator("h4").innerText();
  await node.getByRole("button", { name: "Start", exact: true }).click();
  await expect(panel).not.toBeVisible();
  await startNodeRepl(page, title);
  await runTerminalCommand(page, "ps -A | grep '[n]ode' >/dev/null && printf '%s%s\\n' LOCAL_ACTIVITY_ RUNNING", "LOCAL_ACTIVITY_RUNNING");
  expect(page.url()).toBe(originalUrl);
  expect(await currentComputerMetadata(page)).toMatchObject(originalMetadata);
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  await panel.getByLabel("Find activities", { exact: true }).fill("node");
  await node.getByRole("button", { name: "Start", exact: true }).click();
  await expect(panel).not.toBeVisible();
  await expect(page.getByRole("tab", { name: title, exact: true })).toHaveCount(1);
  await startNodeRepl(page, title);
  await runTerminalCommand(page, "test \"$(ps -A | grep -c '[n]ode')\" -eq 1 && printf '%s%s\\n' LOCAL_REPLACEMENT_ OK", "LOCAL_REPLACEMENT_OK");
  await expect(page.getByRole("button", { name: "Network session: not connected", exact: true })).toBeVisible();
  expect(signallingRequests).toBe(0);
  expect(errors).toEqual([]);
});

// Since Rust GPU slice 6 ScummVM and Freeciv are kgpu-display profiles,
// whose Activities start only on a kgpu display machine (ruling H6), so
// this runs on the ScummVM computer rather than a shell computer. The
// ScummVM computer runs scummvm-static (ruling H7).
test("ScummVM can replace its game and hand graphics to Freeciv on the same computer", async ({ page }, testInfo) => {
  test.setTimeout(420_000);
  const errors: string[] = [];
  page.on("pageerror", error => {
    errors.push(error.message);
    console.error("Activity page error:", error.stack);
  });
  await page.goto(await machineUrl(page, "scummvm"));
  const display = page.locator(".kmodeset-surface");
  await expect(display).toBeVisible({ timeout: 180_000 });
  await expect.poll(async () => Number(await display.getAttribute("data-kms-present-count")), { timeout: 180_000 }).toBeGreaterThan(0);
  const originalUrl = page.url();
  const initialOwner = await display.getAttribute("data-kms-owner-pid");
  await page.requestGC();
  await page.getByTestId("kms-dock-action-freeware").click();
  await page.getByTestId("kms-dock-menu-entry-mystery-house").click();
  const terminalText = () => page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows").innerText();
  let gamePid = 0;
  try {
    await expect.poll(async () => {
      const owner = await display.getAttribute("data-kms-owner-pid");
      gamePid = owner !== initialOwner ? Number(owner) : 0;
      return gamePid;
    }, { timeout: 180_000 }).toBeGreaterThan(0);
  } catch (error) {
    const detail = await page.getByTestId("kms-dock-action-error").allTextContents();
    await page.getByRole("button", { name: "Terminal", exact: true }).click();
    const audio = await page.locator("[data-audio-state]").first().getAttribute("data-audio-state");
    await testInfo.attach("scummvm-replacement", {
      body: [...detail, `Audio state ${audio}`, await terminalText()].join("\n"),
      contentType: "text/plain",
    });
    throw error;
  }
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running");
  await expect(page.getByTestId("kms-dock-action-progress")).toHaveCount(0, { timeout: 180_000 });
  await expect(page.getByTestId("kms-dock-action-error")).toHaveCount(0);
  // The display's new owner is the game: the freeware helper names it as
  // it restarts the engine on it (a display machine has no free shell to
  // read /proc from while the engine owns its terminal).
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await expect.poll(terminalText, { timeout: 120_000 })
    .toMatch(/scummvm-play: Starting Hi-Res Adventure #1: Mystery House/);
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  const panel = page.getByRole("region", { name: "Installed activities" });
  await panel.locator('[data-image-activity="freeciv"]').getByRole("button", { name: "Start", exact: true }).click();
  await expect(panel).not.toBeVisible({ timeout: 120_000 });
  await expect(display).toBeVisible({ timeout: 120_000 });
  await expect.poll(async () => {
    const owner = Number(await display.getAttribute("data-kms-owner-pid"));
    return owner !== gamePid ? owner : 0;
  }, { timeout: 120_000 }).toBeGreaterThan(0);
  expect(page.url()).toBe(originalUrl);
  expect(errors).toEqual([]);
  await page.screenshot({ path: resolve(import.meta.dirname, `../../../.scratch/scummvm-freeciv-${testInfo.project.name}.png`) });
});

test("image workspaces start without restarting or changing the saved computer's boot selection", async ({ page }) => {
  test.setTimeout(360_000);
  await page.goto(await machineUrl(page, "shell"));
  await ready(page);
  const originalUrl = page.url();
  const original = await currentComputerMetadata(page);
  await runTerminalCommand(page, "printf 'launcher-disk\\n' > /home/projects/launcher-note; sync && printf '%s%s\\n' LAUNCHER_DISK_ SAVED", "LAUNCHER_DISK_SAVED");
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  const panel = page.getByRole("region", { name: "Installed activities" });
  await panel.getByRole("button", { name: "Apps & Tools", exact: true }).click();
  await panel.getByLabel("Find activities", { exact: true }).fill("node");
  await expect(panel.getByRole("button", { name: /Restart/ })).toHaveCount(0);
  await panel.locator('[data-image-activity="node"]').getByRole("button", { name: "Start", exact: true }).click();
  await expect(panel).not.toBeVisible({ timeout: 120_000 });
  await ready(page);
  expect(page.url()).toBe(originalUrl);
  expect(await currentComputerMetadata(page)).toMatchObject(original);
  await page.getByRole("tab", { name: "TTY1", exact: true }).click();
  await runTerminalCommand(page, "test \"$(cat /home/projects/launcher-note)\" = launcher-disk && printf '%s%s\\n' LAUNCHER_RESTART_ OK", "LAUNCHER_RESTART_OK");
  await page.reload();
  await ready(page);
  expect((await currentComputerMetadata(page)).profileId).toBe(original.profileId);
  await runTerminalCommand(page, "test \"$(cat /home/projects/launcher-note)\" = launcher-disk && printf '%s%s\\n' LAUNCHER_RELOAD_ OK", "LAUNCHER_RELOAD_OK");
});

test("WordPress activity opens its running service without restarting its database or computer", async ({ page }) => {
  test.setTimeout(360_000);
  await page.goto(await machineUrl(page, "wordpress-mariadb"));
  await expect(previewFrame(page, "WordPress MariaDB").locator("body")).toContainText(/Hello world|WordPress on Kandelo/i, { timeout: 240_000 });
  const originalUrl = page.url();
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await page.getByRole("tab", { name: "TTY1", exact: true }).click();
  await ready(page);
  const databaseBefore = await runTerminalCommand(page, "ps -A | grep '[m]ariadbd' | awk '{print $1}'");
  expect(databaseBefore.output.trim()).toMatch(/^\d+$/);
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  const panel = page.getByRole("region", { name: "Installed activities" });
  await panel.getByRole("button", { name: "Services", exact: true }).click();
  const sharedService = panel.locator('[data-image-activity="wordpress-mariadb"]');
  await expect(sharedService).toBeVisible();
  await expect(sharedService.getByRole("button", { name: "Start locally", exact: true })).toHaveCount(0);
  await sharedService.getByRole("button", { name: "Network...", exact: true }).click();
  const network = page.getByRole("dialog", { name: "Network session", exact: true });
  const invite = network.getByRole("form", { name: "Host activity" });
  await expect(invite.getByLabel("Activity", { exact: true })).toHaveValue(/^(lamp|wordpress-family-vfs)\/service$/);
  await expect(invite.getByRole("button", { name: "Start and get join link", exact: true })).toBeEnabled();
  await network.getByRole("button", { name: "Close", exact: true }).click();
  await panel.getByRole("button", { name: "Services", exact: true }).click();
  await expect(panel.locator('[data-image-activity="wordpress-mariadb"]')).toBeVisible();
  await expect(panel.getByRole("button", { name: /Restart/ })).toHaveCount(0);
  await panel.locator('[data-image-activity="wordpress-mariadb"]').getByRole("button", { name: /^(Start|Open)$/ }).click();
  await expect(panel).not.toBeVisible({ timeout: 120_000 });
  await expect(previewFrame(page, "WordPress MariaDB").locator("body")).toContainText(/Hello world|WordPress on Kandelo/i, { timeout: 120_000 });
  expect(page.url()).toBe(originalUrl);
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await page.getByRole("tab", { name: "TTY1", exact: true }).click();
  await ready(page);
  const databaseAfter = await runTerminalCommand(page, "ps -A | grep '[m]ariadbd' | awk '{print $1}'");
  expect(databaseAfter.output.trim()).toBe(databaseBefore.output.trim());
});

// Since Rust GPU slice 6 /usr/bin/modeset links the kgpu driver
// (kandelo-gl) with no old-stack variant (ruling H2). A shell computer is
// not a kgpu display machine and runs it ordinary, outside any memory
// group, so the kgpu device refuses it: eglInitialize fails with one
// kandelo-gl diagnostic and the program exits, with no fallback and no
// frame. The computer is neither replaced nor rebooted.
test("a plain shell runs the kgpu modeset program and reports that it needs a display computer", async ({ page }) => {
  test.setTimeout(240_000);
  const kernels: string[] = [];
  page.on("worker", worker => { if (worker.url().includes("browser-kernel-worker-entry")) kernels.push(worker.url()); });
  await page.goto(await machineUrl(page, "shell"));
  await ready(page);
  const original = await currentComputerMetadata(page);
  const kernelCount = kernels.length;
  expect(kernelCount).toBe(1);
  await expect(page.getByRole("button", { name: "Graphics", exact: true })).toBeDisabled();
  const result = await runTerminalCommand(page,
    "status=0; /usr/bin/modeset 2>&1 || status=$?; printf 'modeset exit %s\\n' \"$status\"",
    /modeset exit \d+/);
  expect(result.output).toContain("kandelo-gl: eglInitialize: the GPU serves only memory-group programs, and this process is not one (EOPNOTSUPP); "
    + "on a kgpu display computer, start it from the dock or with `kandelo-page-terminal --display=kms COMMAND`");
  // The terminal's rows join without newlines, so count the prefix.
  expect(result.output.split("kandelo-gl: ")).toHaveLength(2);
  expect(result.output).toContain("fluid: eglInitialize failed");
  expect(result.output).not.toContain("fluid: simulation ready");
  expect(Number(/modeset exit (\d+)/.exec(result.output)![1])).not.toBe(0);
  expect(kernels).toHaveLength(kernelCount);
  expect(await currentComputerMetadata(page)).toMatchObject(original);
});

// Since Rust GPU slice 6 the modeset and SDL2 Activities are kgpu-display
// profiles, which a shell computer lists but cannot start (ruling H6): it
// is not a kgpu display machine. LÖVE is the old-stack KMS Activity that
// starts here, before and after the framebuffer one.
test("graphical image activities switch between KMS and framebuffer without rebooting or closing independent activities", async ({ page }, testInfo) => {
  test.setTimeout(480_000);
  const kernels: string[] = [];
  const errors: string[] = [];
  page.on("worker", worker => { if (worker.url().includes("browser-kernel-worker-entry")) kernels.push(worker.url()); });
  page.on("pageerror", error => errors.push(error.message));
  await page.goto(await machineUrl(page, "shell"));
  await ready(page);
  const originalUrl = page.url();
  const original = await currentComputerMetadata(page);
  const kernelCount = kernels.length;
  expect(kernelCount).toBe(1);
  await runTerminalCommand(page, "printf '%s\\n' \"$PPID\" > /home/projects/activity-shell-pid; printf 'live-activity\\n' > /home/projects/live-activity-note; sync && printf '%s%s\\n' LIVE_NOTE_ SAVED", "LIVE_NOTE_SAVED");
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  const panel = page.getByRole("region", { name: "Installed activities" });
  await panel.locator('[data-image-activity="node"]').getByRole("button", { name: "Start", exact: true }).click();
  await expect(panel).not.toBeVisible();
  await startNodeRepl(page);
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  await panel.getByRole("button", { name: "Demos", exact: true }).click();
  for (const id of ["modeset", "sdl2"]) {
    const row = panel.locator(`[data-image-activity="${id}"]`);
    await expect(row.getByRole("button", { name: "Start", exact: true })).toBeDisabled();
    await expect(row).toContainText(KGPU_ACTIVITY_NEEDS_DISPLAY_MACHINE);
  }
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  await expect(panel).not.toBeVisible();
  for (const id of ["love", "doom", "love"]) {
    await page.getByRole("button", { name: "Activities", exact: true }).click();
    await panel.getByRole("button", { name: "Apps & Tools", exact: true }).click();
    await expect(panel.getByRole("button", { name: /Restart/ })).toHaveCount(0);
    await panel.locator(`[data-image-activity="${id}"]`).getByRole("button", { name: "Start", exact: true }).click();
    await expect(panel).not.toBeVisible({ timeout: 120_000 });
    if (id === "doom") {
      const canvas = page.locator("canvas.kframebuffer-canvas").first();
      await expect(canvas).toBeVisible({ timeout: 120_000 });
      await expect.poll(() => canvas.evaluate((element: HTMLCanvasElement) => {
        const pixels = element.getContext("2d")!.getImageData(0, 0, element.width, element.height).data;
        const colors = new Set<number>();
        for (let offset = 0; offset < pixels.length; offset += 4) {
          colors.add((pixels[offset] << 16) | (pixels[offset + 1] << 8) | pixels[offset + 2]);
          if (colors.size > 8) break;
        }
        return colors.size;
      }), { timeout: 120_000 }).toBeGreaterThan(8);
      const framebufferTitle = page.locator(".kdemo-surface-title").filter({ hasText: "/DEV/FB0" });
      await expect(framebufferTitle).toContainText(/pid \d+/, { timeout: 60_000 });
    } else {
      const surface = page.locator(".kmodeset-surface");
      try {
        await expect(surface).toBeVisible({ timeout: 120_000 });
        await expect(surface).not.toHaveAttribute("data-kms-owner-pid", "0");
      } catch (error) {
        await page.getByRole("button", { name: "Terminal", exact: true }).click();
        const tabs = await page.getByRole("tab").allTextContents();
        const terminal = await page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows").innerText();
        await testInfo.attach(`${id}-activity`, { body: [...tabs, terminal].join("\n"), contentType: "text/plain" });
        throw error;
      }
      await expect.poll(async () => Number(await surface.getAttribute("data-kms-present-count")), { timeout: 120_000 }).toBeGreaterThan(2);
    }
    expect(kernels).toHaveLength(kernelCount);
    expect(page.url()).toBe(originalUrl);
    expect(await currentComputerMetadata(page)).toMatchObject(original);
  }
  await page.screenshot({ path: resolve(import.meta.dirname, `../../../.scratch/dynamic-activities-${testInfo.project.name}.png`) });
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  await expect(panel.getByRole("heading", { name: "Open activities", exact: true })).toHaveCount(0);
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await page.getByRole("tab", { name: "TTY1", exact: true }).click();
  await runTerminalCommand(page, "kill -0 \"$(cat /home/projects/activity-shell-pid)\" && test \"$(cat /home/projects/live-activity-note)\" = live-activity && ps -A | grep '[n]ode' >/dev/null && printf '%s%s\\n' UNRELATED_ACTIVITY_ PRESERVED", "UNRELATED_ACTIVITY_PRESERVED");
  expect(errors).toEqual([]);
});
