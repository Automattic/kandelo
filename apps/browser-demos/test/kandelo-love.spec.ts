import { setInternalsOpen } from "./support/dock";
import { modeBox } from "./support/kms-geometry";
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoMachine } from "./support/kandelo-machine";
import { encodeBootDescriptor } from "../../../web-libs/kandelo-session/src/boot-descriptor";
import { createInlineBootInput } from "../../../web-libs/kandelo-session/src/boot-inputs";
import type { BootDescriptor } from "../../../web-libs/kandelo-session/src/kernel-host";
import { armReplayCapture, markReplayCapture } from "./support/kgpu-replay-capture";

const games = [
  ["pong", "Pong"], ["snake", "Snake"], ["breakout", "Breakout"],
  ["asteroids", "Asteroids"], ["bytepath", "BYTEPATH"], ["snkrx", "SNKRX"],
] as const;

// Observe actual Web Audio samples, not just device-open diagnostics. The
// analyser receives host output only; no guest memory crosses this boundary.
async function installAudioProbe(page: Page) {
  await page.addInitScript(() => {
    const state = window as typeof window & { loveAudioPeak: number };
    state.loveAudioPeak = 0;
    const Original = window.AudioWorkletNode;
    window.AudioWorkletNode = class extends Original {
      constructor(context: BaseAudioContext, name: string, options?: AudioWorkletNodeOptions) {
        super(context, name, options);
        if (name !== "kandelo-pcm-output") return;
        const analyser = context.createAnalyser();
        analyser.fftSize = 2048;
        const silent = context.createGain();
        silent.gain.value = 0;
        this.connect(analyser);
        analyser.connect(silent);
        silent.connect(context.destination);
        const samples = new Float32Array(analyser.fftSize);
        // The test page owns this timer and graph; page teardown releases it.
        setInterval(() => {
          analyser.getFloatTimeDomainData(samples);
          for (const sample of samples) state.loveAudioPeak = Math.max(state.loveAudioPeak, Math.abs(sample));
        }, 10);
      }
    };
  });
}

async function showDemo(page: Page) {
  await setInternalsOpen(page, false);
  await page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true }).click();
}

async function flips(page: Page): Promise<number> {
  const text = await page.locator("body").innerText();
  return Number(text.match(/(\d+)\s*flips\s*·/i)?.[1] ?? -1);
}

async function terminalText(page: Page, game?: string): Promise<string> {
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  const rows = page.locator(".xterm-rows");
  await expect.poll(async () => (await rows.allTextContents()).join("\n"))
    .toContain("love: using upstream");
  // The persistent terminal renders replayed PTY output asynchronously when
  // shown. Wait for this game's command, not a previous game's renderer line.
  if (game !== undefined) {
    await expect.poll(async () => (await rows.allTextContents()).join("\n"))
      .toContain(`/usr/share/love/examples/${game}`);
  }
  return (await rows.allTextContents()).join("\n");
}

test("LÖVE menu launches all six games through the native renderer @slow", async ({ page }) => {
  test.setTimeout(900_000);
  const errors: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  page.on("console", message => {
    if (message.type() === "error" || /\[webgl\].*failed|GL_INVALID_|GL_OUT_OF_MEMORY|WebGL: INVALID_/.test(message.text())) {
      errors.push(message.text());
    }
  });
  await installAudioProbe(page);
  await armReplayCapture(page);
  await gotoMachine(page, "love");
  await page.bringToFront();
  await showDemo(page);
  const canvas = page.locator(".kmachine-primary-slot:not(.is-hidden) canvas").first();
  await expect(canvas).toBeVisible({ timeout: 180_000 });
  await expect(page.getByText(/Waiting for PAGE_FLIP on CRTC/)).toBeHidden({ timeout: 180_000 });
  // LÖVE's computer is a kgpu display machine (slice 7 Task 7, ruling J6):
  // the GPU worker's presenter draws it, and the surface controls name it.
  await expect.poll(() => page.locator(".kdemo-surface-controls").allTextContents()
    .then(text => text.join(" ")), { timeout: 180_000 }).toMatch(/·\s*kgpu\b/i);

  const menuButton = page.getByTestId("kms-dock-action-games");
  await menuButton.click();
  const menu = page.getByTestId("kms-dock-menu-games");
  await expect(menu.getByRole("menuitem")).toHaveCount(games.length);
  for (const [id, label] of games) {
    await expect(page.getByTestId(`kms-dock-menu-entry-${id}`)).toContainText(label);
  }
  await page.keyboard.press("Escape");

  // Return to Pong too, proving the last custom loop releases the display.
  for (const [index, [id]] of [...games, games[0]].entries()) {
    if (index > 0) {
      await menuButton.click();
      await page.getByTestId(`kms-dock-menu-entry-${id}`).click();
      await expect(menuButton).toBeDisabled();
      await expect(menuButton).toBeEnabled({ timeout: 180_000 });
      await expect(page.getByTestId("kms-dock-action-status")).toBeHidden({ timeout: 180_000 });
      if (await page.getByTestId("kms-dock-action-error").count()) {
        const error = await page.getByTestId("kms-dock-action-error").innerText();
        throw new Error(`${id}: ${error}\n${await terminalText(page)}`);
      }
      await expect(page.getByTestId("kms-dock-action-error")).toHaveCount(0);
    }
    await expect(page.locator('[data-audio-active="true"]')).toHaveCount(1, { timeout: 120_000 });
    await expect.poll(async () => {
      if (await page.locator(".kpcm-audio-enable").isVisible()) await page.locator(".kpcm-audio-enable").click();
      return page.locator('[data-audio-state]').getAttribute("data-audio-state");
    }, { timeout: 30_000 }).toBe("running");
    await expect(canvas).toBeVisible({ timeout: 60_000 });
    await expect.poll(() => flips(page), { timeout: 120_000 }).toBeGreaterThan(0);
    // Reset after the old process has exited and the new one has rendered;
    // a drained tail from the previous game must not satisfy this assertion.
    await page.evaluate(() => { (window as typeof window & { loveAudioPeak: number }).loveAudioPeak = 0; });
    const coreIndex = ["pong", "snake", "breakout", "asteroids"].indexOf(id);
    if (coreIndex >= 0) {
      await canvas.click();
      await page.keyboard.press("Escape");
      await page.keyboard.press(String(coreIndex + 1));
    }
    await expect.poll(() => page.evaluate(() =>
      (window as typeof window & { loveAudioPeak: number }).loveAudioPeak), {
      timeout: 120_000, message: `${id} must produce nonzero audio samples`,
    }).toBeGreaterThan(0.001);
    // Sustained flips prove the guest is running its loop after startup.
    const before = await flips(page);
    await expect.poll(() => flips(page), { timeout: 30_000 }).toBeGreaterThan(before + 5);
    if (index === 0) await markReplayCapture(page, "love-pong");
    if (id === "bytepath") {
      // The completed intro draws a gold input prompt and an orange command
      // list in the lower console. Earlier boot text can also be gold.
      // J12: the fractions are of the mode, read in its client box; the
      // canvas is the display frame, with the mode letterboxed in it.
      await expect.poll(async () => {
        const screenshot = await page.screenshot({ clip: await modeBox(page, canvas) });
        return page.evaluate(async encoded => {
          const bitmap = await createImageBitmap(await (await fetch(
            `data:image/png;base64,${encoded}`,
          )).blob());
          const { width, height } = bitmap;
          const context = new OffscreenCanvas(width, height).getContext("2d")!;
          context.drawImage(bitmap, 0, 0);
          bitmap.close();

          const consoleWidth = Math.floor(width * 0.26);
          const consoleTop = Math.floor(height * 0.55);
          const pixels = context.getImageData(0, consoleTop, consoleWidth, height - consoleTop).data;
          let promptPixels = 0;
          let commandPixels = 0;
          for (let y = consoleTop; y < height; y++) {
            for (let x = 0; x < consoleWidth; x++) {
              const i = ((y - consoleTop) * consoleWidth + x) * 4;
              const [r, g, b] = [pixels[i], pixels[i + 1], pixels[i + 2]];
              if (x >= width * 0.02 && x < width * 0.055 && y >= height * 0.8 &&
                  r > 205 && g > 145 && b < 150 && r - g > 28 && g - b > 52) {
                promptPixels++;
              }
              if (x >= width * 0.09 && y < height * 0.92 &&
                  r > 170 && g >= 45 && g < 133 && b < 103 && r - g > 70 && g - b > 20) {
                commandPixels++;
              }
            }
          }
          return { promptVisible: promptPixels > 20, commandsVisible: commandPixels > 200 };
        }, screenshot.toString("base64"));
      }, { timeout: 120_000, intervals: [1_000] }).toEqual({
        promptVisible: true,
        commandsVisible: true,
      });
    }
    // BYTEPATH's upstream introduction starts dark. Require visible rendering,
    // as well as flips, before capturing the selected game's surface.
    await expect.poll(async () => (await canvas.screenshot()).byteLength, {
      timeout: 120_000, intervals: [1_000, 2_000, 5_000],
    }).toBeGreaterThan(5_000);
    await expect(page.getByTestId("kms-dock-action-error")).toHaveCount(0);
    await canvas.screenshot({ path: test.info().outputPath(`${id}.png`) });
    // Mount the terminal view so guest stderr is available for inspection.
    await terminalText(page, id);
    // Terminal replay is incremental. Wait for this command's audio line,
    // rather than an earlier renderer line or the previous game's output.
    const currentOutput = () => page.locator(".xterm-rows").allTextContents()
      .then(rows => {
        const text = rows.join("\n");
        return text.slice(text.lastIndexOf(`/usr/share/love/examples/${id}`));
      });
    await expect.poll(currentOutput).toContain("love: audio output via SDL2/dsp on /dev/dsp");
    const terminal = await currentOutput();
    expect(terminal, id).toContain(`/usr/share/love/examples/${id}`);
    expect(terminal, id).toContain("love: audio output via SDL2/dsp on /dev/dsp");
    expect(terminal, id).not.toMatch(/lovefb:.*(?:error|main\.lua:)|configured command failed/);
    await showDemo(page);
  }
  expect(errors).toEqual([]);
});

// Read the rendered probe, since the production canvas belongs to a worker.
async function pointerMarker(canvas: ReturnType<Page["locator"]>) {
  // J12: the marker is read in the mode's client box (see gamePoint).
  const bytes = await canvas.page().screenshot({ clip: await modeBox(canvas.page(), canvas) });
  return canvas.page().evaluate(async (base64) => {
    const bitmap = await createImageBitmap(await (await fetch(`data:image/png;base64,${base64}`)).blob());
    const scratch = new OffscreenCanvas(bitmap.width, bitmap.height);
    const context = scratch.getContext("2d")!;
    context.drawImage(bitmap, 0, 0);
    bitmap.close();
    const scale = Math.min(scratch.width / 960, scratch.height / 540);
    const originX = (scratch.width - 960 * scale) / 2;
    const originY = (scratch.height - 540 * scale) / 2;
    const pixels = context.getImageData(0, 0, scratch.width, scratch.height).data;
    let minX = scratch.width, maxX = -1, minY = scratch.height, maxY = -1;
    for (let y = 0; y < scratch.height; y++) {
      for (let x = 0; x < scratch.width; x++) {
        const i = (y * scratch.width + x) * 4;
        if (pixels[i] < 240 || pixels[i + 1] < 240 || pixels[i + 2] < 240) continue;
        minX = Math.min(minX, x); maxX = Math.max(maxX, x);
        minY = Math.min(minY, y); maxY = Math.max(maxY, y);
      }
    }
    if (maxX < minX || maxY < minY) return null;
    return { x: ((minX + maxX + 1) / 2 - originX) / scale,
      y: ((minY + maxY + 1) / 2 - originY) / scale };
  }, bytes.toString("base64"));
}

async function pointerProbeFragment() {
  // A real Lua consumer of the packaged engine, delivered through ordinary
  // boot inputs. No host-side coordinate hook substitutes for LÖVE's API.
  const script = `mkdir -p /tmp/love-pointer-probe
cat > /tmp/love-pointer-probe/main.lua <<'LUA'
function love.load()
  love.graphics.setBackgroundColor(0, 0, 0)
  love.mouse.setVisible(false)
end
function love.draw()
  local x, y = love.mouse.getPosition()
  local w, h = love.graphics.getDimensions()
  x = math.max(8, math.min(w - 8, x))
  y = math.max(8, math.min(h - 8, y))
  love.graphics.setColor(1, 1, 1)
  love.graphics.rectangle("fill", x - 8, y - 8, 16, 16)
end
LUA
# LÖVE runs grouped on its kgpu display machine (slice 7 ruling J6);
# an ordinary exec has no GPU there (ruling H2).
exec kandelo-page-terminal --display=kms "/usr/bin/love /tmp/love-pointer-probe"
`;
  return scriptFragment(script, "love-pointer-probe");
}

async function scriptFragment(script: string, id: string) {
  const descriptor: BootDescriptor = {
    version: 1, id, title: "LÖVE API probe",
    base: "kandelo:shell@abi50",
    runtime: { arch: "wasm32", kernel: "kernel@local", memoryPages: 2048, features: [], time: "real" },
    packages: [], mounts: [{ path: "/", source: "image", ref: "shell.vfs@local" }],
    boot: { argv: ["/bin/login"], cwd: "/root", env: {},
      inputs: [await createInlineBootInput({ id: "script", filename: "pointer.sh",
        bytes: new TextEncoder().encode(script), compression: "gzip" })],
      parameters: { runScript: "script" } },
  };
  return (await encodeBootDescriptor(descriptor)).fragment;
}

// J12: on a kgpu display machine the canvas shows the display-sized frame
// with the mode letterboxed in it at the published geometry, so LÖVE's
// 960 x 540 game area is fitted into the mode's client box, not the
// canvas's.
async function gamePoint(canvas: ReturnType<Page["locator"]>, x: number, y: number) {
  const box = await modeBox(canvas.page(), canvas);
  const scale = Math.min(box.width / 960, box.height / 540);
  return {
    x: box.x + (box.width - 960 * scale) / 2 + x * scale,
    y: box.y + (box.height - 540 * scale) / 2 + y * scale,
  };
}

test("LÖVE pointer tracks device coordinates across the playfield and CSS resize @slow", async ({ page }) => {
  test.setTimeout(240_000);
  await gotoMachine(page, "love", { hash: await pointerProbeFragment() });
  await page.bringToFront();
  await showDemo(page);
  const canvas = page.locator(".kmachine-primary-slot:not(.is-hidden) canvas").first();
  await expect(canvas).toBeVisible({ timeout: 120_000 });
  await expect.poll(() => flips(page), { timeout: 60_000 }).toBeGreaterThan(5);
  await expect.poll(() => pointerMarker(canvas), { timeout: 60_000 }).not.toBeNull();
  for (const viewport of [{ width: 1280, height: 900 }, { width: 920, height: 720 }]) {
    await page.setViewportSize(viewport);
    for (const [x, y] of [[200, 300], [480, 20], [760, 520], [2, 2], [957, 537]]) {
      const expected = { x: Math.max(8, Math.min(952, x)), y: Math.max(8, Math.min(532, y)) };
      await expect.poll(async () => {
        // Responsive layout may finish after setViewportSize resolves.
        // Measure the actual canvas each attempt, then observe that input.
        const point = await gamePoint(canvas, x, y);
        await page.mouse.move(point.x, point.y);
        const observed = await pointerMarker(canvas);
        return observed === null ? Infinity : Math.max(Math.abs(observed.x - expected.x), Math.abs(observed.y - expected.y));
      }, { timeout: 30_000, message: `LÖVE marker must follow pointer at ${x},${y}` }).toBeLessThan(3);
    }
  }
  await canvas.screenshot({ path: test.info().outputPath("pointer-probe.png") });
});


test("LÖVE audio source controls and stream boundaries @slow", async ({ page }) => {
  test.setTimeout(180_000);
  const fragment = await scriptFragment(
    `for attempt in 1 2; do
/usr/bin/love /usr/share/love/examples/audio-check
love_status=$?
echo "love: audio fixture $attempt exited $love_status"
if [ "$love_status" != 0 ]; then exit "$love_status"; fi
done
`,
    "love-audio-api-check",
  );
  await gotoMachine(page, "love", { hash: fragment });
  await page.bringToFront();
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  const output = () => page.locator(".xterm-rows").allTextContents().then(rows => rows.join("\n"));
  await expect.poll(async () => {
    if (await page.locator(".kpcm-audio-enable").isVisible()) {
      await page.locator(".kpcm-audio-enable").click();
    }
    return output();
  }, { timeout: 120_000 }).toContain("love: audio fixture 2 exited 0");
  expect(await output()).toContain("love: audio fixture 1 exited 0");
  expect(await output()).toContain("love: audio API checks passed");
  // Audio activity is latched for the machine's lifetime. A second clean run
  // proves that the first process released the exclusive /dev/dsp device.
  expect(await output()).not.toMatch(/lovefb:.*error|configured command failed/);
});


test("SNKRX optional hand cursor preserves hover behavior on KMSDRM @slow", async ({ page }) => {
  test.setTimeout(180_000);
  // Exercise the installed game's real hover handler after its ordinary
  // engine initialization. Copy only to append the test's entry point.
  const script = `cp -R /usr/share/love/examples/snkrx /tmp/snkrx-cursor-check
cat >> /tmp/snkrx-cursor-check/main.lua <<'LUA'
local originalRun = love.run
function love.run()
  originalRun()
  local button = SteamFollowButton{group = main.current.ui, x = gw/2, y = gh/2}
  button:on_mouse_enter()
  assert(button.selected)
  button:on_mouse_exit()
  assert(not button.selected)
  print('SNKRX: cursor hover ' .. 'check passed')
  return function() return 0 end
end
LUA
# LÖVE runs grouped on its kgpu display machine (slice 7 ruling J6);
# an ordinary exec has no GPU there (ruling H2). It runs in a terminal of
# its own, which stays open after it, so this script starts it in the
# background and shows its output from a file.
kandelo-page-terminal --display=kms "/usr/bin/love /tmp/snkrx-cursor-check > /tmp/snkrx-cursor-check.log 2>&1" &
for i in $(seq 1 90); do grep -q 'hover check' /tmp/snkrx-cursor-check.log 2>/dev/null && break; sleep 1; done
cat /tmp/snkrx-cursor-check.log
`;
  await gotoMachine(page, "love", { hash: await scriptFragment(script, "snkrx-cursor-check") });
  await page.bringToFront();
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  const output = () => page.locator(".xterm-rows").allTextContents().then(rows => rows.join("\n"));
  await expect.poll(async () => {
    if (await page.locator(".kpcm-audio-enable").isVisible()) await page.locator(".kpcm-audio-enable").click();
    return output();
  }, { timeout: 120_000 }).toContain("SNKRX: cursor hover check passed");
  expect(await output()).not.toMatch(/lovefb:.*error|configured command failed/);
});
