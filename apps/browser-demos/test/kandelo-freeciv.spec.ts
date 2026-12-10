import { test } from "./support/persistent-page";
import { expect, type Locator, type Page } from "../playwright-test";
import { gotoMachine as gotoDefaultMachine } from "./support/kandelo-machine";
import { writeFileSync } from "node:fs";
import { networkInterfaces } from "node:os";
import { buildTerminalCommand, parseTerminalCommandResult } from "./support/terminal-command";
import { canvasPosition, kmsDisplaySettled, kmsGeometry, modeBox, modePixels, modePixelToClient, sinkCanvas, type ClientRect } from "./support/kms-geometry";
import { armReplayCapture, markReplayCapture } from "./support/kgpu-replay-capture";

const running = (page: Page) => expect(page.locator(".kdock-status-text"))
  .toHaveAttribute("data-status", "running", { timeout: 180_000 });
// The sink canvas carries the presenter's display-sized frames, with
// Freeciv's mode letterboxed inside at the rectangle Rust publishes
// (`data-kms-geometry`). Every aim, clip and offset below is measured from
// that mode rectangle (`modeBox`), not from the canvas's box: on the old
// stack the canvas was the mode; on a kgpu display machine it is the frame
// (Rust GPU slice 7 Task 4, ruling J12).
const canvas = (page: Page) => sinkCanvas(page);
/** Click `position`, measured from the mode's top left in CSS pixels. */
type ModeClick = Omit<NonNullable<Parameters<Locator["click"]>[0]>, "position"> & { position: { x: number; y: number } };
async function clickMode(page: Page, options: ModeClick) {
  await canvas(page).click({ ...options, position: await canvasPosition(page, canvas(page), options.position) });
}
test.beforeEach(async ({ page }) => {
  const observe = (target: Page) => {
    target.on("pageerror", error => console.log(`browser error: ${error.message}`));
    target.on("console", message => {
      if (["error", "warning"].includes(message.type())) console.log(`browser ${message.type()}: ${message.text()}`);
    });
    target.on("requestfailed", request => console.log(`request failed: ${request.url()} ${request.failure()?.errorText}`));
    target.on("response", response => {
      if (response.url().endsWith("/freeciv.zip")) console.log(`Freeciv archive: ${response.url()}`);
    });
  };
  observe(page);
  page.context().on("page", observe);
});
async function showGame(page: Page, { pointerLock = false } = {}) {
  // Absolute-input regressions explicitly release browser capture. Dedicated
  // capture cases retain it and drive native relative movement instead.
  // Do not replace requestPointerLock or pretend a request succeeded.
  await page.evaluate(keep => {
    const scope = globalThis as any;
    scope.__retainPointerLock = keep;
    if (!scope.__releaseTestPointerLock) {
      scope.__releaseTestPointerLock = () => {
        if (!scope.__retainPointerLock && document.pointerLockElement) document.exitPointerLock();
      };
      document.addEventListener("pointerlockchange", scope.__releaseTestPointerLock);
    }
    scope.__releaseTestPointerLock();
  }, pointerLock);
  await page.getByRole("button", { name: "Graphics", exact: true }).click({ timeout: 60_000 });
  await expect(canvas(page)).toBeVisible({ timeout: 60_000 });
  await expect(page.getByText(/Waiting for PAGE_FLIP on CRTC/)).toBeHidden({ timeout: 120_000 });
  await expect.poll(async () => (await canvas(page).screenshot()).byteLength,
    { timeout: 60_000 }).toBeGreaterThan(5_000);
}
async function terminalLines(page: Page) {
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  // The machine's own launcher runs in TTY1. A relaunch asks the page for a
  // display terminal (kandelo-page-terminal), which runs the launcher in a
  // tab of its own named by its command line, so read the newest such tab
  // when there is one. A hidden xterm keeps parsing output but does not
  // necessarily repaint its DOM, so reading a hidden terminal's rows can
  // mistake an old server log for a still-running process.
  const relaunched = page.getByRole("tab", { name: /^freeciv-play\b/ }).last();
  await (await relaunched.count() ? relaunched : page.getByRole("tab", { name: "TTY1", exact: true })).click();
  const screen = page.locator(".kshell-terminal-slot:not([hidden]) .xterm-screen");
  await screen.screenshot(); // Observe its painted screen before hiding it again.
  const output = await page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows").evaluate(
    node => [...node.children].map(row => row.textContent).join("\n"));
  const demo = page.getByRole("button", { name: "Graphics", exact: true });
  if (await demo.isEnabled()) await demo.click();
  return output;
}
/** The selected terminal: an activity runs in a tab of its own, not TTY1. */
async function activityTerminal(page: Page) {
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  const output = await page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows").evaluate(
    node => [...node.children].map(row => row.textContent).join("\n"));
  const demo = page.getByRole("button", { name: "Graphics", exact: true });
  if (await demo.isEnabled()) await demo.click();
  return output;
}
async function guestCommand(page: Page, command: string) {
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await page.getByRole("button", { name: "New terminal", exact: true }).click();
  const slot = page.locator(".kshell-terminal-slot:not([hidden])");
  const transcript = () => slot.locator(".xterm-rows").innerText();
  await expect.poll(transcript, { timeout: 60_000 }).toMatch(/maker@[^:\s]+:[^\r\n]*\$\s*$/);
  const protocol = buildTerminalCommand(command);
  await slot.locator(".xterm-screen").click();
  await page.keyboard.insertText(protocol.command);
  await page.keyboard.press("Enter");
  await expect.poll(async () => parseTerminalCommandResult(await transcript(), protocol), { timeout: 60_000 })
    .toBeDefined();
  const result = parseTerminalCommandResult(await transcript(), protocol)!;
  expect(result.exitCode, result.output).toBe(0);
  return result.output;
}

// Keep native widget regressions at their explicit saved 960x540 mode.
// The separate fresh-profile case below checks the product's 150% default.
// Configure this through the real guest settings file and normal relaunch.
async function gotoMachine(...args: Parameters<typeof gotoDefaultMachine>) {
  await gotoDefaultMachine(...args);
  const [page, profile] = args;
  if (profile !== "freeciv") return;
  await running(page);
  await showGame(page);
  await waitForMainMenu(page);
  await clickMode(page, { position: await menuPosition(page, "quit") });
  await expect(page.getByRole("button", { name: "Terminal", exact: true }))
    .toHaveAttribute("aria-current", "true", { timeout: 30_000 });
  await expect.poll(() => page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows").innerText())
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$\s*$/);
  await guestCommand(page, [
    'mkdir -p "$HOME/.freeciv"',
    'printf "[client]\\nmigration_sdl2_from_sdl=TRUE\\nflag_sdl2_default_screen_size_set=TRUE\\ngui_sdl2_screen.width=960\\ngui_sdl2_screen.height=540\\nsound_effects_volume=25\\n" > "$HOME/.freeciv/freeciv-client-rc-3.2"',
  ].join("\n"));
  // With no display owner the Demo tab is correctly unavailable. Relaunch
  // from the real shell rather than trying to open the old preview's controls.
  // This second terminal also verifies relaunches follow the actual display
  // owner instead of assuming the primary terminal owns every game. Every
  // terminal is ordinary on a kgpu display machine (maintainer ruling
  // 2026-12-02), where the client's GL needs a memory group, so it asks the
  // page for a grouped display terminal, the way the driver's diagnostic
  // tells a user to.
  await page.keyboard.insertText("kandelo-page-terminal --display=kms /usr/bin/freeciv");
  await page.keyboard.press("Enter");
  await expect(canvas(page)).toBeVisible({ timeout: 60_000 });
  // Dispatch completion can leave the previous menu on screen. Observe
  // the replacement client's selected scanout before sending its input.
  await expect(page.getByText(/960×540 · \d+ flips/i)).toBeVisible({ timeout: 60_000 });
  // The selected scanout precedes the main menu: wait for its widgets.
  await waitForMainMenu(page);
}

async function nativeAction(page: Page, action: () => Promise<unknown>) {
  const box = await modeBox(page);
  const screenshot = () => page.screenshot({ clip: box, scale: "css" });
  const before = await screenshot();
  await action();
  // Cursor planes present independently; motion must not require a scene flip.
  await expect.poll(async () => Buffer.compare(before, await screenshot()),
    { timeout: 30_000 }).not.toBe(0);
}

// The cursor plane (J12: composited, not a canvas). On a kgpu display
// machine the GPU worker's presenter composites SDL's cursor plane into the
// frames the sink canvas shows; there is no kernel-worker cursor canvas to
// isolate or probe. These read it the way kandelo-sdl2's cursor case does:
// the sink's pixels in a 32 x 32 square of mode pixels around a point,
// through the published geometry, against the same square read while the
// cursor was elsewhere. SDL's default cursor is an arrow whose body runs
// down and right of its tip, its hotspot.
const CURSOR_SQUARE = 32;
const cursorSquare = (page: Page, at: { x: number; y: number }) => modePixels(page, canvas(page),
  Math.round(at.x) - CURSOR_SQUARE / 2, Math.round(at.y) - CURSOR_SQUARE / 2, CURSOR_SQUARE, CURSOR_SQUARE);
/** The square's pixels that changed by more than 24 in a channel, as
 * offsets in mode pixels from the square's centre. */
function cursorChanges(before: number[], after: number[]) {
  const out: [number, number][] = [];
  for (let i = 0; i < before.length; i += 4) {
    if (Math.max(Math.abs(before[i]! - after[i]!), Math.abs(before[i + 1]! - after[i + 1]!),
      Math.abs(before[i + 2]! - after[i + 2]!)) > 24) {
      out.push([(i / 4) % CURSOR_SQUARE - CURSOR_SQUARE / 2, Math.floor(i / 4 / CURSOR_SQUARE) - CURSOR_SQUARE / 2]);
    }
  }
  return out;
}
/** The arrow's tip, as the top left of its changed pixels relative to the
 * square's centre, once an arrow's worth of pixels has changed. */
function arrowTip(changes: [number, number][]) {
  if (changes.length <= 20) return null;
  return { x: Math.min(...changes.map(([x]) => x)), y: Math.min(...changes.map(([, y]) => y)) };
}
/** Where the arrow's tip lands, relative to mode point `at`, once the
 * pointer moves there. `before` is the square around `at` read while the
 * cursor was outside it. */
async function arrowTipAt(page: Page, at: { x: number; y: number }, before: number[]) {
  let tip: { x: number; y: number } | null = null;
  await expect.poll(async () => (tip = arrowTip(cursorChanges(before, await cursorSquare(page, at)))) !== null,
    { timeout: 15_000 }).toBe(true);
  const centre = { x: Math.round(at.x), y: Math.round(at.y) };
  return { x: centre.x + tip!.x - at.x, y: centre.y + tip!.y - at.y };
}
/** The page point mode point `at` is shown at. */
async function modeClient(page: Page, at: { x: number; y: number }) {
  return modePixelToClient(page, canvas(page), at.x, at.y);
}

// Native coordinates follow the actual scanout, including the minimum mode
// on small panes. CSS size and browser device density are separate concerns.
// The point is the centre of mode pixel (x, y) through the published
// geometry, measured from the mode's top left like every other offset here.
async function nativePosition(page: Page, x: number, y: number) {
  const { mode } = await kmsGeometry(page);
  const box = await modeBox(page);
  const point = await modePixelToClient(page, canvas(page), x < 0 ? mode.width + x : x, y < 0 ? mode.height + y : y);
  return { x: point.x - box.x, y: point.y - box.y };
}
async function menuPosition(page: Page, entry: "new" | "options" | "quit") {
  return nativePosition(page, -100, -({ new: 170, options: 55, quit: 32 }[entry]));
}

// Observe a painted native panel rather than racing the guest's next frame.
// The point is in CSS pixels from the mode's top left, or computed from the
// mode box and the mode's size, both read on every sample so the point
// follows the published geometry when a relaunched client's mode replaces
// the previous one.
type PanelOffset = number | ((box: ClientRect, mode: { width: number; height: number }) => number);
async function waitForPanel(page: Page, x: PanelOffset, y: PanelOffset, visible = true) {
  await expect.poll(async () => {
    const box = await modeBox(page);
    const { mode } = await kmsGeometry(page);
    const at = (offset: PanelOffset) => typeof offset === "number" ? offset : offset(box, mode);
    const png = await page.screenshot({ clip: { x: box.x + at(x), y: box.y + at(y), width: 1, height: 1 } });
    return page.evaluate(async encoded => {
      const bytes = Uint8Array.from(atob(encoded), c => c.charCodeAt(0));
      const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
      const sample = new OffscreenCanvas(1, 1).getContext("2d")!;
      sample.drawImage(bitmap, 0, 0, 1, 1);
      const [r, g, b] = sample.getImageData(0, 0, 1, 1).data;
      bitmap.close();
      return r > 160 && g > 140 && b > 110;
    }, png.toString("base64"));
  }, { timeout: 30_000 }).toBe(visible);
}

// A started client takes input only once its page is painted. Freeciv
// builds each page (the main menu, the lobby) in an idle callback, which
// gui_event_loop runs after it has drained SDL's queue (set_client_page
// -> update_queue_add -> add_idle_callback; gui-sdl2/gui_main.c). A click
// read before the page exists finds no widget at its position and is
// dropped (main_mouse_button_down_handler). The platform delivers it: an
// SDL_EVENT_LOGGING trace shows the press read at the loop's first poll,
// before the page's first flush, while the screen is still black (slice 7
// Task 4b). Painted widgets exist, so cases wait for the page's pixels,
// never for a frame count or a delay.
async function waitForMainMenu(page: Page) {
  // Sample the menu above the audio status overlay, which can stay visible
  // until the browser has an output sink and the user activates audio. The
  // point is in mode pixels: 30 from the right is inside the menu panel's
  // right margin, right of every entry's label, at any scale. A point a
  // fixed number of CSS pixels in moves across the labels as the scale
  // changes: 60 CSS pixels in at 1.12 CSS pixels per mode pixel (a 1280 x
  // 720 page showing 960 x 540) landed on the "r" of "Join Pubserver".
  await waitForPanel(page, (box, mode) => box.width - 30 * box.width / mode.width,
    (box, mode) => box.height - 120 * box.height / mode.height);
}
// The lobby (chatline.c popup_conn_list_dialog) covers the whole mode with
// light panels; the main menu shows dark red art at this point. The server
// prints "has connected" before the client has built the lobby, so a case
// clicks Start only once the lobby is painted.
async function waitForLobby(page: Page) {
  await waitForPanel(page, 60, 80);
}
// The game page too: the server prints "rules the" before the client has
// built it, and a black frame or the leaving lobby can come first. The
// lobby's light panel gives way, then the unit panel's light background
// (mode pixel (-30, -95) from the bottom right, right of the unit's name)
// is painted with the page. Its controls take clicks only later: the
// page's widgets stay hidden to hit testing (WF_HIDDEN, which
// find_next_widget_at_pos skips, though their pixels are drawn) until
// real_menus_update runs in the running state (menu.c), so a click on the
// top-left Options button before then is a map click. The same update
// draws the focused unit's gold order buttons centred at the bottom, so
// those painted are the signal that the page's controls are live. Plains
// and desert have the same warm colour, so the signal is the buttons'
// shape: at least three separate gold runs of button size along the row,
// where terrain gives one long run or scattered pixels.
async function waitForGamePage(page: Page) {
  await waitForPanel(page, 60, 80, false);
  const unitPanel = await nativePosition(page, -30, -95);
  await waitForPanel(page, unitPanel.x, unitPanel.y);
  const { mode } = await kmsGeometry(page);
  let runs: number[] = [];
  try {
    await expect.poll(async () => {
      const strip = await modePixels(page, canvas(page), Math.round(mode.width / 2) - 120, mode.height - 22, 240, 1);
      const gold = [];
      for (let i = 0; i < strip.length; i += 4) {
        gold.push(strip[i]! > 150 && strip[i + 1]! > 100 && strip[i + 2]! < 100 && strip[i]! > strip[i + 2]! + 80);
      }
      // A run broken by one off pixel is one button's antialiasing.
      for (let x = 1; x + 1 < gold.length; x++) if (gold[x - 1] && gold[x + 1]) gold[x] = true;
      runs = [];
      let run = 0;
      for (const on of [...gold, false]) {
        if (on) run++;
        else if (run > 0) { runs.push(run); run = 0; }
      }
      return runs.filter(length => length >= 6 && length <= 80).length >= 3 && runs.every(length => length <= 80);
    }, { timeout: 30_000 }).toBe(true);
  } catch (error) {
    console.error(`game page order buttons not found; gold runs ${JSON.stringify(runs)}`);
    throw error;
  }
}

// The empty center of the Options titlebar is a long light horizontal run.
// A single warm map pixel is insufficient: terrain can have the same color.
async function waitForOptions(page: Page, visible = true) {
  await waitForTitlebar(page, -50, -220, visible);
}
async function waitForNationPicker(page: Page, visible = true) {
  const box = await modeBox(page);
  await expect.poll(async () => {
    const png = await page.screenshot({ scale: "css", clip: {
      x: box.x + box.width / 2 + 100, y: box.y + box.height / 2 - 360,
      width: 150, height: 6,
    } });
    return page.evaluate(async encoded => {
      const bitmap = await createImageBitmap(new Blob([
        Uint8Array.from(atob(encoded), c => c.charCodeAt(0)),
      ], { type: "image/png" }));
      const ctx = new OffscreenCanvas(150, 6).getContext("2d")!;
      ctx.drawImage(bitmap, 0, 0); bitmap.close();
      const pixels = ctx.getImageData(0, 0, 150, 6).data;
      for (let y = 0; y < 6; y++) {
        let dark = 0;
        for (let x = 0; x < 150; x++) {
          const i = (y * 150 + x) * 4;
          if (pixels[i] < 160 && pixels[i + 1] < 160 && pixels[i + 2] < 160) dark++;
        }
        if (dark > 142) return true;
      }
      return false;
    }, png.toString("base64"));
  }, { timeout: 15_000 }).toBe(visible);
}
async function waitForTitlebar(page: Page, xOffset: number, yOffset: number, visible = true, width = 150) {
  const box = await modeBox(page);
  await expect.poll(async () => {
    const png = await page.screenshot({ scale: "css", clip: {
      x: box.x + box.width / 2 + xOffset, y: box.y + box.height / 2 + yOffset,
      width, height: 1,
    } });
    return page.evaluate(async encoded => {
      const bitmap = await createImageBitmap(new Blob([
        Uint8Array.from(atob(encoded), c => c.charCodeAt(0)),
      ], { type: "image/png" }));
      const sample = new OffscreenCanvas(150, 1).getContext("2d")!;
      sample.drawImage(bitmap, 0, 0, 150, 1);
      const pixels = sample.getImageData(0, 0, 150, 1).data;
      bitmap.close();
      let light = 0;
      for (let i = 0; i < pixels.length; i += 4) {
        if (pixels[i] > 220 && pixels[i + 1] > 210 && pixels[i + 2] > 180) light++;
      }
      return light > 142;
    }, png.toString("base64"));
  }, { timeout: 10_000 }).toBe(visible);
}

// Wait for the native editor to own text input before typing a command.
async function waitForChatInput(page: Page) {
  const box = await modeBox(page);
  await expect.poll(async () => {
    const png = await page.screenshot({ scale: "css", clip: {
      x: box.x + box.width / 2 - 175, y: box.y + box.height / 2 + 2,
      width: 350, height: 1,
    } });
    return page.evaluate(async encoded => {
      const bitmap = await createImageBitmap(new Blob([
        Uint8Array.from(atob(encoded), c => c.charCodeAt(0)),
      ], { type: "image/png" }));
      const sample = new OffscreenCanvas(350, 1).getContext("2d")!;
      sample.drawImage(bitmap, 0, 0, 350, 1);
      const pixels = sample.getImageData(0, 0, 350, 1).data;
      bitmap.close();
      let light = 0;
      for (let i = 0; i < pixels.length; i += 4) {
        if (pixels[i] > 220 && pixels[i + 1] > 210 && pixels[i + 2] > 180) light++;
      }
      return light > 340;
    }, png.toString("base64"));
  }, { timeout: 10_000 }).toBe(true);
}

/**
 * Start the launcher again at TTY1's prompt. The running client may belong
 * to another terminal, so first end whichever process owns the display, as
 * a person would from a shell of their own, and wait for it to exit.
 */
async function relaunch(page: Page, mode: "host" | "join" | "local") {
  const graphics = page.getByRole("button", { name: "Graphics", exact: true });
  if (await graphics.isEnabled()) await graphics.click();
  const owner = await page.locator(".kmodeset-surface").first().getAttribute("data-kms-owner-pid");
  if (owner && owner !== "0") {
    await guestCommand(page, `kill -TERM ${owner}\nwhile kill -0 ${owner} 2>/dev/null; do sleep 1; done`);
  }
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await page.getByRole("tab", { name: "TTY1", exact: true }).click();
  const slot = page.locator(".kshell-terminal-slot:not([hidden])");
  await expect.poll(() => slot.locator(".xterm-rows").innerText(), { timeout: 30_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$\s*$/);
  await slot.locator(".xterm-screen").click();
  // TTY1 is an ordinary shell on a kgpu display machine (maintainer ruling
  // 2026-12-02); the client starts grouped through a display terminal.
  // kandelo-page-terminal takes the command line as one argument.
  await page.keyboard.insertText(`kandelo-page-terminal --display=kms 'freeciv-play ${mode}'`);
  await page.keyboard.press("Enter");
  // The new client owns the display once it presents its first frame.
  await expect(graphics).toBeEnabled({ timeout: 60_000 });
  await graphics.click();
  const surface = page.locator(".kmodeset-surface").first();
  await expect.poll(() => surface.getAttribute("data-kms-owner-pid"), { timeout: 60_000 })
    .toMatch(new RegExp(`^(?!${owner ?? "0"}$)[1-9]\\d*$`));
  const presented = Number(await surface.getAttribute("data-kms-present-count"));
  await expect.poll(async () => Number(await surface.getAttribute("data-kms-present-count")), { timeout: 60_000 })
    .toBeGreaterThan(presented);
}

test.afterEach(async ({ page }, info) => {
  if (info.status === info.expectedStatus) return;
  await page.evaluate(() => document.exitPointerLock());
  await page.screenshot({ path: test.info().outputPath("freeciv-browser-failure.png") });
  writeFileSync(test.info().outputPath("freeciv-browser-failure.txt"), await page.locator("body").innerText());
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  writeFileSync(test.info().outputPath("freeciv-browser-terminal.txt"), await page.locator("body").innerText());
});

test("Freeciv's SDL2 client renders its main menu", async ({ page }) => {
  // Why: this portable canvas render gate must cover every supported engine.
  test.setTimeout(240_000);
  console.log("Resolving and booting the Freeciv machine");
  await armReplayCapture(page);
  await gotoDefaultMachine(page, "freeciv");
  console.log(`Boot URL: ${page.url()}`);
  writeFileSync(test.info().outputPath("freeciv-current-demo-url.txt"), page.url());
  await expect(page.locator(".kdock-status-text"))
    .toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await showGame(page);
  await waitForMainMenu(page);
  await markReplayCapture(page, "freeciv-main-menu");
  await page.screenshot({ path: test.info().outputPath("freeciv-main-menu.png") });
  // The presented frame reproduces Freeciv's own main-page art. The theme's
  // themes/gui-sdl2/human/intro.png (640 x 480) darkens its middle third
  // (x 212-429) by a factor of 0.80 from row 220 down, and draw_intro_gfx
  // scales it to the mode, so the slice 6 screenshots' "shade bands" are the
  // art (slice 7 Task 5). Red channel values below are the asset's at the
  // same fractions of the mode: just outside and just inside each edge of
  // that third, below the globe (row 0.8) and in the undarkened red band
  // above the Messages window (row 0.025). A blend, alpha or colour defect
  // that darkened, lightened or flattened the scene would move them.
  const { mode } = await kmsGeometry(page);
  const red = async (fx: number, fy: number) => {
    const px = await modePixels(page, canvas(page), Math.round(fx * mode.width) - 1, Math.round(fy * mode.height) - 1, 3, 3);
    let sum = 0;
    for (let i = 0; i < px.length; i += 4) sum += px[i]!;
    return sum / (px.length / 4);
  };
  const columns = [0.32, 0.345, 0.655, 0.68];
  const below = await Promise.all(columns.map(fx => red(fx, 0.8)));
  const above = await Promise.all(columns.map(fx => red(fx, 0.025)));
  console.log(`Main-page art red, row 0.8: ${below.map(v => v.toFixed(1))}; row 0.025: ${above.map(v => v.toFixed(1))}`);
  [107, 89, 89, 107].forEach((expected, i) => expect(Math.abs(below[i]! - expected), `row 0.8 column ${columns[i]}`).toBeLessThanOrEqual(6));
  [107, 111, 111, 107].forEach((expected, i) => expect(Math.abs(above[i]! - expected), `row 0.025 column ${columns[i]}`).toBeLessThanOrEqual(6));
});

test("overlapping mouse buttons produce distinct kernel input records", async ({ page, browserName }) => {
  test.skip(browserName !== "chromium", "trusted mouse chord regression targets Chromium");
  test.setTimeout(120_000);
  await page.addInitScript(() => {
    (globalThis as any).__mouseButtonTrace = [];
    const post = Worker.prototype.postMessage;
    Worker.prototype.postMessage = function (message: any, ...rest: any[]) {
      const records = message?.type === "input_event_batch_inject" ? message.records
        : message?.type === "input_event_inject" ? [message] : [];
      for (const event of records) {
        if (event.device === 1 && event.ev_type === 1) {
          (globalThis as any).__mouseButtonTrace.push([event.code, event.value]);
        }
      }
      return Reflect.apply(post, this, [message, ...rest]);
    };
  });
  await gotoMachine(page, "freeciv");
  await running(page);
  await showGame(page);
  const box = await modeBox(page);
  await waitForPanel(page, box.width - 60, box.height - 60);
  await page.mouse.move(box.x + 300, box.y + 180);
  await page.evaluate(() => { (globalThis as any).__mouseButtonTrace = []; });
  // Pointer Events use pointermove for the second press and first release.
  // Observe the real worker messages without replacing their dispatch.
  await page.mouse.down({ button: "left" });
  await page.mouse.down({ button: "right" });
  await page.mouse.up({ button: "left" });
  await page.mouse.up({ button: "right" });
  await page.mouse.move(box.x + 310, box.y + 180);
  const events = await page.evaluate(() => (globalThis as any).__mouseButtonTrace);
  writeFileSync(test.info().outputPath("freeciv-mouse-chord-events.json"), JSON.stringify(events));
  expect(events).toEqual([[272, 1], [273, 1], [272, 0], [273, 0]]);
  // Simulate an OS/browser transition that loses both release notifications.
  // The next trusted movement reports buttons=0 and must end the old press.
  await page.evaluate(() => {
    (globalThis as any).__mouseButtonTrace = [];
    const block = (e: Event) => e.stopImmediatePropagation();
    window.addEventListener("pointerup", block, true);
    window.addEventListener("lostpointercapture", block, true);
    (globalThis as any).__unblockPointerRelease = () => {
      window.removeEventListener("pointerup", block, true);
      window.removeEventListener("lostpointercapture", block, true);
    };
  });
  try {
    await page.mouse.down({ button: "left" });
    await page.mouse.up({ button: "left" });
    await page.mouse.move(box.x + 330, box.y + 180);
  } finally {
    await page.evaluate(() => (globalThis as any).__unblockPointerRelease());
  }
  expect(await page.evaluate(() => (globalThis as any).__mouseButtonTrace))
    .toEqual([[272, 1], [272, 0]]);
  const input = await page.context().newCDPSession(page);
  await input.send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
  await page.evaluate(() => { (globalThis as any).__mouseButtonTrace = []; });
  try {
    await input.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [
      { id: 1, x: box.x + 300, y: box.y + 180 },
    ] });
    await expect.poll(() => page.evaluate(() => (globalThis as any).__mouseButtonTrace))
      .toEqual([[272, 1]]);
    // A hovering mouse is a different pointer; its buttons=0 must not
    // release the finger that owns the guest's current drag.
    await page.mouse.move(box.x + 350, box.y + 180);
    expect(await page.evaluate(() => (globalThis as any).__mouseButtonTrace))
      .toEqual([[272, 1]]);
  } finally {
    await input.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
    await input.send("Emulation.setTouchEmulationEnabled", { enabled: false });
    await input.detach();
  }
  expect(await page.evaluate(() => (globalThis as any).__mouseButtonTrace))
    .toEqual([[272, 1], [272, 0]]);
  // Require real native buttons to accept subsequent clicks, twice.
  for (let i = 0; i < 2; i++) {
    await clickMode(page, { position: await menuPosition(page, "options") });
    await waitForPanel(page, box.width / 2 + 100, box.height / 2 + 100);
    if (i === 1) await page.screenshot({ path: test.info().outputPath("freeciv-pointer-recovery.png"), scale: "css" });
    await page.keyboard.press("Escape");
    await waitForPanel(page, box.width / 2 + 100, box.height / 2 + 100, false);
  }
});

// Keep real ICE evidence when a local peer connection fails; successful
// application startup cannot explain a transport failure before TCP joins.
async function recordPeerRoute(page: Page) {
  await page.addInitScript(() => {
    const Native = RTCPeerConnection;
    const traces: any[] = [];
    const byConnection = new WeakMap<RTCPeerConnection, any>();
    (globalThis as any).__freecivPeerRoutes = traces;
    const connections: RTCPeerConnection[] = [];
    (globalThis as any).__freecivPeerConnections = connections;
    globalThis.RTCPeerConnection = class extends Native {
      constructor(...args: ConstructorParameters<typeof Native>) {
        super(...args);
        connections.push(this);
        const trace = { candidates: [] as string[], candidateTimes: [] as any[], errors: [] as any[],
          descriptionReads: [] as any[], states: [] as any[], stats: [] as any[] };
        traces.push(trace);
        byConnection.set(this, trace);
        let sampling = false;
        const sampleStats = () => {
          if (sampling || this.connectionState === "closed") return;
          sampling = true;
          const at = performance.now();
          void this.getStats().then(report => {
            trace.stats.push({ at, records: [...report.values()].filter(record =>
              ["candidate-pair", "local-candidate", "remote-candidate", "transport"].includes(record.type)) });
          }, error => trace.stats.push({ at, error: String(error) })).finally(() => {
            sampling = false;
            if (trace.stats.length > 128) trace.stats.shift();
          });
        };
        // Failure handlers close RTC immediately; a later getStats() can be
        // empty. Retain bounded samples from the live connection instead.
        const sampler = window.setInterval(() => {
          if (["connected", "failed", "closed"].includes(this.connectionState)) window.clearInterval(sampler);
          else sampleStats();
        }, 500);
        this.addEventListener("icecandidate", event => {
          if (event.candidate) {
            trace.candidates.push(event.candidate.candidate);
            trace.candidateTimes.push({ at: performance.now(), type: event.candidate.type });
          }
        });
        this.addEventListener("icecandidateerror", event => trace.errors.push({
          at: performance.now(), url: event.url, code: event.errorCode, message: event.errorText,
        }));
        for (const event of ["connectionstatechange", "iceconnectionstatechange", "icegatheringstatechange"]) {
          this.addEventListener(event, () => {
            trace.states.push({
              at: performance.now(), connection: this.connectionState,
              ice: this.iceConnectionState, gathering: this.iceGatheringState,
              remote: this.remoteDescription?.sdp.split("\r\n")
                .filter(line => line.startsWith("a=candidate:")),
            });
            sampleStats();
          });
        }
      }
      get localDescription() {
        const description = super.localDescription;
        const trace = byConnection.get(this);
        // The single-code publisher reads this getter after its gather wait.
        // Record that exact candidate set, independently of later events.
        trace?.descriptionReads.push({ at: performance.now(), gathering: this.iceGatheringState,
          candidates: description?.sdp.split("\r\n").filter(line => line.startsWith("a=candidate:")),
        });
        return description;
      }
    } as typeof Native;
  });
}

test.describe("local Freeciv peer routing", () => {
  test.skip(({ browserName }) => browserName !== "chromium", "the local peer fixture uses Chromium's ICE candidate flags");
  // Chromium's own IP-permission tests require a media grant to enumerate
  // non-default interfaces, including loopback. This isolated test context
  // grants permission without opening a microphone. Production asks for none.
  // https://github.com/chromium/chromium/blob/main/content/browser/webrtc/webrtc_ip_permissions_browsertest.cc
  test.use({ permissions: ["microphone"] });

  test("two Freeciv clients start a game over a network session", async ({ browser, page }) => {
    test.setTimeout(480_000);
    page.setDefaultTimeout(15_000);
    await recordPeerRoute(page);
    console.log("Booting the multiplayer host");
    await gotoMachine(page, "freeciv");
    await running(page);
    await showGame(page);
    console.log("Hosting the Freeciv activity from the dock's network session button");
    await page.getByRole("button", { name: "Network session: not connected", exact: true }).click();
    const form = page.getByRole("form", { name: "Host activity" });
    await form.getByLabel("Activity", { exact: true }).selectOption("freeciv-browser-bundle/game");
    await form.getByLabel("Your name", { exact: true }).fill("Alice");
    await form.getByRole("button", { name: "Start activity", exact: true }).click();
    await expect(page.locator("[data-network-link]")).toHaveAttribute("data-network-link", /#ks1=/, { timeout: 120_000 });
    const link = await page.locator("[data-network-link]").getAttribute("data-network-link");
    await page.locator(".knetwork .kshare-x").click();
    await expect.poll(() => activityTerminal(page), { timeout: 90_000 })
      .toMatch(/Alice has connected from (?:localhost|127\.0\.0\.1)/);
    console.log("Host client connected; opening the invited machine");
    const context = await browser.newContext({ permissions: ["microphone"] });
    const joiner = await context.newPage();
    joiner.setDefaultTimeout(15_000);
    await recordPeerRoute(joiner);
    try {
      await joiner.goto(link!, { waitUntil: "domcontentloaded" });
      await running(joiner);
      console.log("Joining Freeciv from the invitation");
      await joiner.getByRole("form", { name: "Join activity" })
        .getByLabel("Your name", { exact: true }).fill("Bob");
      await joiner.getByRole("form", { name: "Join activity" })
        .getByRole("button", { name: "Join and play Freeciv", exact: true }).click();
      await expect.poll(() => activityTerminal(page), { timeout: 180_000 })
        .toMatch(/Bob has connected from 10\.89\.0\.2/);
      // Chromium can select loopback or another address assigned to this
      // machine. Require both nominated endpoints to be local host candidates
      // so the fixture proves a direct route without rewriting SDP.
      const hostAddresses = Object.values(networkInterfaces())
        .flatMap(addresses => (addresses ?? []).map(({ address }) => address));
      for (const player of [page, joiner]) {
        await expect.poll(() => player.evaluate(async addresses => {
          const sameHost = new Set(addresses);
          for (const rtc of (globalThis as any).__freecivPeerConnections as RTCPeerConnection[]) {
            const report = await rtc.getStats();
            for (const transport of report.values()) {
              if (transport.type !== "transport" || !transport.selectedCandidatePairId) continue;
              const pair = report.get(transport.selectedCandidatePairId);
              if (pair?.state !== "succeeded" || !pair.nominated) continue;
              const endpoints = [pair.localCandidateId, pair.remoteCandidateId]
                .map(id => report.get(id));
              if (endpoints.every(candidate =>
                candidate?.candidateType === "host" && sameHost.has(candidate.address)
              )) return true;
            }
          }
          return false;
        }, hostAddresses), { timeout: 15_000 }).toBe(true);
      }
      await showGame(page);
      await showGame(joiner);
      await page.screenshot({ path: test.info().outputPath("freeciv-network-host.png") });
      await joiner.screenshot({ path: test.info().outputPath("freeciv-network-joiner.png") });
      console.log("Both lobbies rendered; starting the game from each client");
      // Both players press Freeciv's own Start button in the connection lobby.
      for (const player of [page, joiner]) {
        const box = await modeBox(player);
        expect(box).not.toBeNull();
        await clickMode(player, { position: { x: box!.width * 0.925, y: box!.height * 0.95 } });
      }
      await expect.poll(() => activityTerminal(page), { timeout: 90_000 }).toMatch(/rules the/);
      await showGame(page);
      await showGame(joiner);
      // End a turn from both keyboards and observe the year/status strip
      // change on each real game display after the server advances the turn.
      const headers = [];
      for (const player of [page, joiner]) {
        const display = await modeBox(player);
        expect(display).not.toBeNull();
        const clip = { x: display!.x + 300, y: display!.y + 3, width: 480, height: 12 };
        headers.push({ player, clip, before: await player.screenshot({ clip }) });
      }
      for (const player of [page, joiner]) {
        await canvas(player).focus();
        await player.keyboard.press("Shift+Enter", { delay: 100 });
      }
      for (const { player, clip, before } of headers) {
        await expect.poll(async () => Buffer.compare(before, await player.screenshot({ clip })),
          { timeout: 60_000 }).not.toBe(0);
      }
      await page.screenshot({ path: test.info().outputPath("freeciv-game-host.png") });
      await joiner.screenshot({ path: test.info().outputPath("freeciv-game-joiner.png") });
    } finally {
      for (const [name, player] of [["host", page], ["joiner", joiner]] as const) {
        // Each repeat owns its evidence: a later successful session must never
        // overwrite the candidate pairs from the intermittent failure.
        const evidencePath = test.info().outputPath(`peer-${name}-routes.json`);
        writeFileSync(evidencePath, JSON.stringify(
          await player.evaluate(() => (globalThis as any).__freecivPeerRoutes)
            .catch(error => ({ error: String(error) })), null, 2));
        await test.info().attach(`peer-${name}-routes`, { path: evidencePath, contentType: "application/json" });
      }
      await context.close();
    }
  });

});

test("New Game launches Freeciv's own local server child", async ({ page, browserName }) => {
  test.skip(browserName !== "chromium", "graphical acceptance targets Chromium");
  test.setTimeout(240_000);
  page.setDefaultTimeout(15_000);
  await gotoMachine(page, "freeciv");
  await running(page);
  await showGame(page);
  const box = await modeBox(page);
  expect(box).not.toBeNull();
  // Start New Game in the upstream menu, anchored above the bottom edge.
  await waitForPanel(page, box!.width - 60, box!.height - 60);
  await nativeAction(page, async () => clickMode(page, { position: await menuPosition(page, "new") }));

  // Observe the real child through /proc from a separate guest login shell.
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await page.getByRole("button", { name: "New terminal", exact: true }).click();
  const slot = page.locator(".kshell-terminal-slot:not([hidden])");
  const transcript = () => slot.locator(".xterm-rows").innerText();
  await expect.poll(transcript, { timeout: 60_000 }).toMatch(/maker@[^:\s]+:[^\r\n]*\$\s*$/);
  const protocol = buildTerminalCommand([
    "for path in /proc/[0-9]*/cmdline; do",
    "  command=$(tr '\\0' ' ' < \"$path\" 2>/dev/null)",
    "  case \"$command\" in",
    "    /usr/libexec/freeciv/server.wasm\\ *|freeciv-server\\ *) printf 'FREECIV_LOCAL_SERVER=%s\\n' \"$command\" ;;",
    "  esac",
    "done",
  ].join("\n"));
  await slot.locator(".xterm-screen").click();
  await page.keyboard.insertText(protocol.command);
  await page.keyboard.press("Enter");
  await expect.poll(async () => parseTerminalCommandResult(await transcript(), protocol), { timeout: 60_000 })
    .toMatchObject({ exitCode: 0, output: expect.stringMatching(/FREECIV_LOCAL_SERVER=.*-p 5557 .*--bind localhost/) });
  await showGame(page);
  // The lobby paints chat text in the otherwise empty top-left of the
  // intro screen. Wait for that real frame, not only for the child spawn.
  const display = await modeBox(page);
  expect(display).not.toBeNull();
  await expect.poll(async () => (await page.screenshot({ clip: {
    x: display!.x, y: display!.y, width: 250, height: 60,
  } })).byteLength, { timeout: 60_000 }).toBeGreaterThan(1_000);
  await page.screenshot({ path: test.info().outputPath("freeciv-local-lobby.png") });
});

// These are native display pixels inside the guest, with the same CSS pane.
// Exercise the upstream settings UI at both ordinary and Retina density.
for (const density of [1, 2]) {
  test.describe(`Freeciv at ${density}x display density`, () => {
    test.use({
      // Chromium also needs its native compositor density for ResizeObserver's
      // device-pixel box. Keep the persistent profile at both densities.
      nativeDeviceScaleFactor: density,
      deviceScaleFactor: density,
      viewport: { width: 1440, height: 1000 },
    });
    test("quitting returns focus to the terminal and a new client reopens the display", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "direct-display handoff targets Chromium");
      test.setTimeout(180_000);
      await gotoDefaultMachine(page, "freeciv");
      await running(page);
      await showGame(page, { pointerLock: true });
      const display = page.locator(".kmodeset-surface");
      const firstOwner = await display.getAttribute("data-kms-owner-pid");
      const box = await modeBox(page);
      await waitForPanel(page, box.width - 60, box.height - 60);

      const expectTerminalHandoff = async () => {
        // No Terminal click or focus repair: the real lifecycle must hand
        // the selected pane and keyboard back to the existing shell.
        await expect(page.getByRole("button", { name: "Terminal", exact: true }))
          .toHaveAttribute("aria-current", "true", { timeout: 30_000 });
        await expect(canvas(page)).toHaveCount(0);
        await expect.poll(() => page.evaluate(() => document.pointerLockElement === null)).toBe(true);
        await expect.poll(() => page.evaluate(() => document.activeElement?.classList.contains("xterm-helper-textarea")))
          .toBe(true);
        const terminal = page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows");
        await expect(terminal).toBeVisible();
        await expect.poll(() => terminal.innerText()).toMatch(/maker@[^:\s]+:[^\r\n]*\$\s*$/);
        return terminal;
      };

      await clickMode(page, { position: await menuPosition(page, "quit") });
      const terminal = await expectTerminalHandoff();
      const releasedFrame = Number(await display.getAttribute("data-kms-present-count"));
      // The shell the quit hands back is ordinary (maintainer ruling
      // 2026-12-02), so the new client starts grouped through a display
      // terminal, and that terminal is the one the second quit hands back.
      await page.keyboard.insertText('printf "FIRST_FREECIV_EXIT=%s\\n" "$?"; kandelo-page-terminal --display=kms /usr/bin/freeciv');
      await page.keyboard.press("Enter");
      await expect.poll(() => terminal.innerText()).toMatch(/^FIRST_FREECIV_EXIT=0$/m);
      await expect(canvas(page)).toBeVisible({ timeout: 60_000 });
      await expect.poll(() => display.getAttribute("data-kms-owner-pid")).not.toBe(firstOwner);
      await expect.poll(async () => Number(await display.getAttribute("data-kms-present-count")))
        .toBeGreaterThan(releasedFrame);
      // The new client's first present is SDL's black modeset, before its
      // main menu exists; a Quit sent then is dropped (waitForMainMenu).
      await waitForMainMenu(page);
      await clickMode(page, { position: await menuPosition(page, "quit") });
      await expectTerminalHandoff();
      await page.keyboard.insertText('printf "SECOND_FREECIV_EXIT=%s\\n" "$?"');
      await page.keyboard.press("Enter");
      await expect.poll(() => terminal.innerText()).toMatch(/^SECOND_FREECIV_EXIT=0$/m);
      await page.screenshot({ path: test.info().outputPath(`freeciv-auto-terminal-${density}.png`), scale: "css" });
    });

    test("cursor pixels and menu targets stay aligned as the viewport fits down and up", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "direct-display cursor acceptance targets Chromium");
      test.setTimeout(180_000);
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      for (const viewport of [{ width: 1440, height: 1000 }, { width: 800, height: 700 },
        { width: 650, height: 1000 }, { width: 1440, height: 1000 }]) {
        await page.setViewportSize(viewport);
        // A viewport change moves the pane for 180 ms more: the dock's width
        // follows it in a CSS transition, its height changes on the way,
        // and the pane reports each step (six display modes at 800 x 700,
        // the last ~190 ms after the change). Measure the display once it
        // shows the kernel's answer to the pane's last report.
        await kmsDisplaySettled(page);
        // J12: the canvas no longer fits the mode's 16:9 aspect. On a kgpu
        // display machine it shows the display-sized frame, with the
        // 960 x 540 mode letterboxed inside at the published geometry, so
        // the former checks that its box is the viewport's width and 9/16 of
        // it are dropped. What stays: the display follows the pane at the
        // pane's aspect, its frame fills the pane, the mode spans the pane
        // along its limiting axis, and the cursor and Options target align,
        // in mode pixels. The display is the pane's size at the image's
        // 150% scale; a pane under the connector's 640 x 480 minimum is
        // scaled up as a whole, keeping its aspect (preferred_mode_size in
        // crates/runtime-core/src/dri/modes.rs). Waiting for the display that this
        // pane asks for also keeps the aims below off a frame from the
        // previous size.
        const pane = page.getByRole("region", { name: "Graphics viewport" });
        // The host measures the pane with ResizeObserver's fractional
        // contentRect, so read the fractional box here too.
        const content = () => pane.evaluate(element => {
          const style = getComputedStyle(element);
          const rect = element.getBoundingClientRect();
          return {
            width: rect.width - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)
              - parseFloat(style.borderLeftWidth) - parseFloat(style.borderRightWidth),
            height: rect.height - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom)
              - parseFloat(style.borderTopWidth) - parseFloat(style.borderBottomWidth),
          };
        });
        const followed = async () => {
          const size = await content();
          const { frame } = await kmsGeometry(page);
          const want = { width: size.width / 1.5, height: size.height / 1.5 };
          // Even alignment moves an axis by up to 2 pixels, so the aspect
          // is compared within 1%.
          const sameAspect = Math.abs(frame.width / frame.height - size.width / size.height)
            < 0.01 * (size.width / size.height);
          const sized = want.width < 640 || want.height < 480
            ? frame.width === 640 || frame.height === 480
            : Math.abs(frame.width - want.width) <= 2 && Math.abs(frame.height - want.height) <= 2;
          return { ok: sameAspect && sized, size, frame };
        };
        let last: Awaited<ReturnType<typeof followed>> | undefined;
        try {
          await expect.poll(async () => (last = await followed()).ok, { timeout: 30_000 }).toBe(true);
        } catch (error) {
          console.error(`display did not follow the pane: ${JSON.stringify({ viewport, last })}`);
          throw error;
        }
        await expect.poll(async () => {
          const size = await content();
          const frame = (await canvas(page).boundingBox())!;
          // The frame is the pane's aspect up to its even alignment (2 mode
          // pixels, 3 CSS pixels at 150%), so it fills one axis and comes
          // within 4 pixels of the other.
          const [dw, dh] = [Math.abs(frame.width - size.width), Math.abs(frame.height - size.height)];
          return Math.min(dw, dh) <= 1 && Math.max(dw, dh) <= 4;
        }).toBe(true);
        {
          // The mode spans the pane along the axis its 16:9 aspect limits,
          // as it did when the canvas was the mode.
          const size = await content();
          const mode = await modeBox(page);
          const spans = Math.abs(mode.width - size.width) <= 2 || Math.abs(mode.height - size.height) <= 2;
          expect(spans, JSON.stringify({ viewport, size, mode })).toBe(true);
        }
        const box = await modeBox(page);
        const fit = Math.min(box.width / 960, box.height / 540);
        // J12, the cursor plane: the cursor is composited into the sink
        // canvas, so hiding the canvas to isolate a cursor canvas leaves
        // nothing. Its pixels are read in the sink through the geometry
        // instead: move off to static menu art, then onto mode pixel
        // (700, 380), and find the arrow's tip there. The tolerance stays
        // 4 CSS pixels from the pointer, the former origin check's; reading
        // the composited frame still catches a cursor drawn at the wrong
        // place. Only the tip is checked, so neither this nor the former
        // origin check catches a cursor drawn at the wrong scale.
        const point = { x: 700, y: 380 };
        const away = { x: 300, y: 300 };
        const awayBefore = await cursorSquare(page, away);
        const awayClient = await modeClient(page, away);
        await page.mouse.move(awayClient.x, awayClient.y);
        await arrowTipAt(page, away, awayBefore);
        const shown = await kmsGeometry(page);
        const before = await cursorSquare(page, point);
        const client = await modeClient(page, point);
        await page.mouse.move(client.x, client.y);
        const tip = await arrowTipAt(page, point, before);
        // Both squares must come from frames with one geometry: a relayout
        // in between compares two different pictures.
        expect(await kmsGeometry(page), "the display was re-laid out between the cursor samples").toEqual(shown);
        expect(Math.hypot(tip.x, tip.y) * fit, JSON.stringify({ viewport, tip })).toBeLessThan(4);
        const viewportElement = page.getByRole("region", { name: "Graphics viewport" });
        expect(await viewportElement.evaluate(el => el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight))
          .toBe(true);
        // Click the visible native Options target after each resize, then
        // observe its painted panel. Cursor coordinates alone do not prove
        // that the scene and hit testing agree.
        await clickMode(page, { position: await menuPosition(page, "options") });
        await waitForPanel(page, box.width / 2 + 60 * fit, box.height / 2 + 60 * fit);
        await page.keyboard.press("Escape");
        await waitForPanel(page, box.width / 2 + 60 * fit, box.height / 2 + 60 * fit, false);
      }
    });

    test("fresh profile uses CSS resolution and quiet first-run sound", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "graphical acceptance targets Chromium");
      test.setTimeout(180_000);
      await gotoDefaultMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      writeFileSync(test.info().outputPath("freeciv-scaled-demo-url.txt"), page.url());
      await expect(page.getByRole("button", { name: "Display settings", exact: true })).toHaveCount(0);
      await page.screenshot({ path: test.info().outputPath(`freeciv-scale-default-${density}.png`), scale: "css" });
      const viewport = (await page.getByRole("region", { name: "Graphics viewport" }).boundingBox())!;
      const preferredWidth = Math.round(viewport.width / 1.5) & ~1;
      const preferredHeight = Math.round(viewport.height / 1.5) & ~1;
      await expect(page.getByText(`${preferredWidth}×${preferredHeight}`, { exact: false })).toBeVisible();
      const box = await modeBox(page);
      // The mode is the pane at 150% with each axis rounded to an even mode
      // pixel (preferred_mode_size in crates/runtime-core/src/dri/modes.rs),
      // so its aspect differs from the pane's by that rounding and either
      // axis can bind the fit: a 1440 x 884.x pane gives 960 x 590, whose
      // height binds and leaves the box 1438.4 wide. The mode fills the pane
      // to within two mode pixels (3 CSS pixels) and keeps its own aspect.
      expect(Math.abs(box.width - viewport.width), JSON.stringify({ box, viewport })).toBeLessThanOrEqual(3);
      expect(Math.abs(box.height - viewport.height), JSON.stringify({ box, viewport })).toBeLessThanOrEqual(3);
      expect(box.height).toBeCloseTo(box.width * preferredHeight / preferredWidth, 0);
      expect(await page.evaluate(() => devicePixelRatio)).toBe(density);
      await waitForMainMenu(page);
      await clickMode(page, { position: await menuPosition(page, "options") });
      await waitForOptions(page);
      const settings = await guestCommand(page,
        'cat "$HOME/.freeciv/freeciv-client-rc-3.2"');
      expect(settings).toMatch(/sound_effects_volume\s*=\s*25\b/);
      const preserved = await guestCommand(page, [
        'sed -i "s/^sound_effects_volume=.*/sound_effects_volume=40/" "$HOME/.freeciv/freeciv-client-rc-3.2"',
        '/usr/bin/freeciv --version',
        'grep "sound_effects_volume" "$HOME/.freeciv/freeciv-client-rc-3.2"',
        'mkdir -p /tmp/explicit-home',
        'HOME=/tmp/explicit-home FREECIV_OPT=/tmp/chosen-options /usr/bin/freeciv --version',
        'test ! -e /tmp/explicit-home/.freeciv/freeciv-client-rc-3.2 || exit 1',
        'mkdir -p /tmp/legacy-home/.freeciv',
        'printf "[client]\\nsound_effects_volume=70\\n" > /tmp/legacy-home/.freeciv/freeciv-client-rc-3.1',
        'HOME=/tmp/legacy-home /usr/bin/freeciv --version',
        'test ! -e /tmp/legacy-home/.freeciv/freeciv-client-rc-3.2',
      ].join("\n"));
      expect(preserved).toMatch(/sound_effects_volume\s*=\s*40\b/);
    });
    test("pointer capture beyond display edges preserves cursor and menu clicks", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "direct-display input regression targets Chromium");
      test.setTimeout(150_000);
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      const box = await modeBox(page);
      await waitForPanel(page, box.width - 60, box.height - 60);
      // J12, the cursor plane: the cursor is composited into the sink
      // canvas by the GPU worker, so the kernel worker's cursor
      // putImageData this case hooked no longer runs. The cursor's
      // position is read from the sink's pixels instead (cursorSquare):
      // the arrow's tip must land within a mode pixel of the pointer's
      // mode position, the former check on the cursor image's origin, with
      // half a pixel more for the sink's resampling to mode pixels.
      const { mode } = await kmsGeometry(page);
      const toMode = (x: number, y: number) => ({ x: x * mode.width / box.width, y: y * mode.height / box.height });
      const near = (tip: { x: number; y: number }) => Math.abs(tip.x) <= 1.5 && Math.abs(tip.y) <= 1.5;
      await page.mouse.move(box.x + 60, box.y + 80);
      await page.mouse.down();
      // Subpixel rounding at the right edge and captured motion below the
      // canvas must never deliver x == width or y == height to SDL.
      await page.mouse.move(box.x + box.width - 0.1, box.y + 80);
      await page.mouse.move(box.x + box.width - 1, box.y + box.height + 20);
      await page.mouse.up();
      // The cursor is at the bottom right corner, outside both squares.
      const first = toMode(120, 80), second = toMode(60, 80);
      const firstBefore = await cursorSquare(page, first);
      await page.mouse.move(box.x + 120, box.y + 80);
      const firstTip = await arrowTipAt(page, first, firstBefore);
      expect(near(firstTip), JSON.stringify(firstTip)).toBe(true);
      // Hovering at an axis maximum must also retain focus, without a
      // pressed button or capture masking an out-of-window coordinate.
      await page.mouse.move(box.x + box.width - 0.1, box.y + 80);
      const secondBefore = await cursorSquare(page, second);
      await page.mouse.move(box.x + 60, box.y + 80);
      const secondTip = await arrowTipAt(page, second, secondBefore);
      expect(near(secondTip), JSON.stringify(secondTip)).toBe(true);
      await clickMode(page, { position: await menuPosition(page, "options") });
      await waitForOptions(page);
      await page.screenshot({ path: test.info().outputPath(`freeciv-edge-cursor-${density}.png`), scale: "css" });
    });

    test("menu music reaches the shared audio output", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "audio acceptance targets Chromium");
      test.setTimeout(150_000);
      await page.addInitScript(() => {
        const Original = globalThis.AudioWorkletNode;
        globalThis.AudioWorkletNode = class extends Original {
          constructor(context: BaseAudioContext, name: string, options?: AudioWorkletNodeOptions) {
            super(context, name, options);
            if (name === "kandelo-pcm-output") {
              const analyser = context.createAnalyser();
              analyser.fftSize = 2048;
              this.connect(analyser);
              const probe = { context, peak: 0 };
              (globalThis as any).__freecivAudio = probe;
              const samples = new Float32Array(analyser.fftSize);
              setInterval(() => {
                analyser.getFloatTimeDomainData(samples);
                for (const sample of samples) probe.peak = Math.max(probe.peak, Math.abs(sample));
              }, 16);
            }
          }
        };
      });
      // Start fresh: the saved-resolution fixture quits a previous client,
      // whose already-played audio must not satisfy this acceptance check.
      await gotoDefaultMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      // A trusted gesture activates the machine's real AudioContext.
      await clickMode(page, { position: { x: 60, y: 80 } });
      const audio = () => page.evaluate(() => {
        const probe = (globalThis as any).__freecivAudio;
        return { state: probe?.context.state, peak: probe?.peak ?? 0,
          sampleRate: probe?.context.sampleRate };
      });
      await expect.poll(async () => (await audio()).state, { timeout: 30_000 }).toBe("running");
      // Measure the production worklet's output, after Freeciv decoded its
      // shipped Ogg menu track and wrote through SDL_mixer and /dev/dsp.
      await expect.poll(async () => (await audio()).peak, { timeout: 30_000 }).toBeGreaterThan(0.01);
      console.log(`Freeciv audio ${density}x: ${JSON.stringify(await audio())}`);
      await page.screenshot({ path: test.info().outputPath(`freeciv-audio-menu-${density}.png`), scale: "css" });
    });

    test("New Game shows filtered nations and readable leader controls", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "native dialog regression targets Chromium");
      test.setTimeout(150_000);
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      const box = await modeBox(page);
      await waitForPanel(page, box.width - 60, box.height - 60);
      await nativeAction(page, async () => clickMode(page, { position: await menuPosition(page, "new") }));
      await waitForPanel(page, 60, 80);
      await nativeAction(page, () => clickMode(page, { position: {
        x: box.width - 165, y: box.height - 24,
      } }));
      await waitForNationPicker(page);
      // Core nations have sparse global IDs. Their first page must still
      // paint real flags immediately, without dragging or changing sets.
      const countPixels = async (x: number, y: number, width: number, height: number,
        kind: "flag" | "text") => {
        const png = await page.screenshot({ scale: "css", clip: {
          x: box.x + box.width / 2 + x, y: box.y + box.height / 2 + y, width, height,
        } });
        return page.evaluate(async ({ encoded, width, height, kind }) => {
          const bitmap = await createImageBitmap(new Blob([
            Uint8Array.from(atob(encoded), c => c.charCodeAt(0)),
          ], { type: "image/png" }));
          const ctx = new OffscreenCanvas(width, height).getContext("2d")!;
          ctx.drawImage(bitmap, 0, 0);
          bitmap.close();
          const pixels = ctx.getImageData(0, 0, width, height).data;
          let matches = 0;
          for (let i = 0; i < pixels.length; i += 4) {
            const [r, g, b] = [pixels[i], pixels[i + 1], pixels[i + 2]];
            if (kind === "flag" ? Math.max(r, g, b) - Math.min(r, g, b) > 80
              : Math.max(r, g, b) < 100) matches++;
          }
          return matches;
        }, { encoded: png.toString("base64"), width, height, kind });
      };
      await expect.poll(() => countPixels(-300, -180, 180, 320, "flag"))
        .toBeGreaterThan(200);
      // Theme fonts and theme controls must remain readable together,
      // without independent font enlargement or compensating dimensions.
      await expect.poll(() => countPixels(195, 80, 100, 20, "text"))
        .toBeGreaterThan(20);
      const leaderButton = { x: box.width / 2 + 240, y: box.height / 2 + 86 };
      const leaderCrop = { x: box.x + box.width / 2 + 160,
        y: box.y + box.height / 2 + 68, width: 160, height: 40 };
      const previous = await page.screenshot({ scale: "css", clip: leaderCrop });
      await nativeAction(page, () => clickMode(page, { position: leaderButton }));
      await page.mouse.move(box.x + 1100, box.y + 300);
      await expect.poll(async () => Buffer.compare(previous,
        await page.screenshot({ scale: "css", clip: leaderCrop }))).not.toBe(0);
      await expect.poll(() => countPixels(195, 80, 100, 20, "text"))
        .toBeGreaterThan(20);
      await page.screenshot({ path: test.info().outputPath(`freeciv-core-picker-fixed-${density}.png`), scale: "css" });
      // Select two different visible entries, then commit through the real
      // server. This exercises filtered row identity as well as painting.
      const selection = { x: box.x + box.width / 2 + 10,
        y: box.y + box.height / 2 - 85, width: 290, height: 70 };
      await nativeAction(page, () => clickMode(page, { position: {
        x: box.width / 2 - 300, y: box.height / 2 - 225,
      } }));
      const first = await page.screenshot({ scale: "css", clip: selection });
      await nativeAction(page, () => clickMode(page, { position: {
        x: box.width / 2 - 300, y: box.height / 2 - 125,
      } }));
      await expect.poll(async () => Buffer.compare(first,
        await page.screenshot({ scale: "css", clip: selection }))).not.toBe(0);
      await nativeAction(page, () => clickMode(page, { position: {
        x: box.width / 2 + 388, y: box.height / 2 + 290,
      } }));
      await waitForNationPicker(page, false);
      // Set up a single starting Settler through the lobby's normal chat
      // command. Unit focus otherwise depends on the random initial stack.
      await nativeAction(page, () => clickMode(page, { position: {
        x: 250, y: box.height - 82,
      } }));
      await page.keyboard.type("/set startunits c", { delay: 30 });
      await nativeAction(page, () => page.keyboard.press("Enter", { delay: 100 }));
      await page.keyboard.type("/set techlevel 0", { delay: 30 });
      await nativeAction(page, () => page.keyboard.press("Enter", { delay: 100 }));
      // Upstream's lobby editor repeats after Enter. Leave it explicitly
      // before activating Start; the port preserves that native behavior.
      await page.keyboard.press("Escape", { delay: 100 });
      await nativeAction(page, () => clickMode(page, { position: {
        x: box.width - 50, y: box.height - 24,
      } }));
      // A dark in-game status strip distinguishes the world from the lobby.
      await expect.poll(() => countPixels(-200, -box.height / 2 + 7, 400, 14, "text"),
        { timeout: 60_000 }).toBeGreaterThan(2_000);
      await page.screenshot({ path: test.info().outputPath(`freeciv-native-new-game-fixed-${density}.png`), scale: "css" });
      writeFileSync(test.info().outputPath("freeciv-current-demo-url.txt"), page.url());
      // Continue the first-turn flow: found a city and change production
      // through the native editor.
      await waitForPanel(page, box.width - 60, box.height - 60);
      await canvas(page).focus();
      await nativeAction(page, () => page.keyboard.press("b", { delay: 100 }));
      await waitForTitlebar(page, -40, -50);
      await nativeAction(page, () => page.keyboard.press("Enter", { delay: 100 }));
      await waitForPanel(page, box.width / 2 + 300, box.height / 2 + 200);
      await nativeAction(page, () => page.keyboard.press("c", { delay: 100 }));
      // Read the painted green commit icon in the editor's left header.
      // Its vertical position follows content metrics, not a fixed row.
      const commitIcon = async () => {
        const clip = { x: box.x + box.width / 2 - 455,
          y: box.y + box.height / 2 - 350, width: 190, height: 220 };
        const png = await page.screenshot({ scale: "css", clip });
        const point = await page.evaluate(async encoded => {
          const bitmap = await createImageBitmap(new Blob([
            Uint8Array.from(atob(encoded), c => c.charCodeAt(0)),
          ], { type: "image/png" }));
          const ctx = new OffscreenCanvas(190, 220).getContext("2d")!;
          ctx.drawImage(bitmap, 0, 0);
          bitmap.close();
          const pixels = ctx.getImageData(0, 0, 190, 220).data;
          let x = 0, y = 0, count = 0;
          for (let i = 0; i < pixels.length; i += 4) {
            const [r, g, b] = [pixels[i], pixels[i + 1], pixels[i + 2]];
            if (r < 140 && g > 90 && g > r * 1.2 && g > b * 1.1) {
              x += (i / 4) % 190; y += Math.floor(i / 4 / 190); count++;
            }
          }
          return count > 10 ? { x: x / count, y: y / count } : null;
        }, png.toString("base64"));
        return point && { x: clip.x + point.x, y: clip.y + point.y };
      };
      await expect.poll(commitIcon).not.toBeNull();
      // The unmodified cards must retain clear bottom padding at the
      // shared display scale.
      await expect.poll(() => countPixels(-250, -190, 650, 2, "text")).toBe(0);
      await page.screenshot({ path: test.info().outputPath(`freeciv-production-fixed-${density}.png`), scale: "css" });
      // The first card is Barracks, or Aqueduct for a river city. With
      // zero random starting technologies, both are predictable choices.
      await nativeAction(page, () => clickMode(page, { position: {
        x: box.width / 2 - 115, y: box.height / 2 - 200,
      } }));
      const commit = (await commitIcon())!;
      await nativeAction(page, () => page.mouse.click(commit.x, commit.y));
      await nativeAction(page, () => page.keyboard.press("Escape", { delay: 100 }));
      await waitForPanel(page, box.width / 2 + 300, box.height / 2 + 200, false);
      const command = async (value: string) => {
        await canvas(page).focus();
        await page.keyboard.press("Tab");
        await waitForChatInput(page);
        await page.keyboard.type(value, { delay: 20 });
        await page.keyboard.press("Enter", { delay: 100 });
      };
      await command("/set compresstype PLAIN");
      await command("/save production-check");
      const script = String.raw`
        BEGIN { FPAT = "([^,]+)|(\"[^\"]*\")" }
        /^\[player0\]/{human=1}
        /^\[/{if ($0 != "[player0]") human=0}
        human && /^nation[[:space:]]*=/{print "NATION:" $0}
        human && /^c=/{
          sub(/^c=\{/, ""); n=split($0,h,",")
          for(i=1;i<=n;i++){gsub(/[^a-z_]/,"",h[i]); c[h[i]]=i}
          rows=1; next
        }
        rows && /^}/{rows=0; next}
        rows {print $(c["currently_building_name"])}
      `;
      const production = await guestCommand(page,
        `save="$HOME/.freeciv/saves/production-check.sav"; attempts=0
         while [ ! -f "$save" ] && [ "$attempts" -lt 10 ]; do
           sleep 1; attempts=$((attempts + 1))
         done
         awk '${script}' "$save"`);
      expect(production).toMatch(/NATION:nation\s*=\s*"Apache"/);
      expect(production).toMatch(/"(?:Aqueduct(?:,[^"]*)?|Barracks)"/);
    });
    test("nation picker scrolling keeps accepting clicks", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "native dialog regression targets Chromium");
      test.setTimeout(120_000);
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      await relaunch(page, "host");
      await expect.poll(() => terminalLines(page), { timeout: 60_000 })
        .toMatch(/has connected from (?:localhost|127\.0\.0\.1)/);
      await showGame(page);
      const box = await modeBox(page);
      writeFileSync(test.info().outputPath("freeciv-current-demo-url.txt"), page.url());
      await waitForLobby(page);
      await nativeAction(page, () => clickMode(page, { position: {
        x: box.width - 165, y: box.height - 24,
      } }));
      await waitForNationPicker(page);
      await page.screenshot({ path: test.info().outputPath(`freeciv-nation-initial-${density}.png`), scale: "css" });
      // The center of the set label excludes the arrow's pressed repaint.
      const labelClip = { x: box.x + box.width / 2 + 211, y: box.y + box.height / 2 - 181,
        width: 58, height: 38 };
      const label = () => page.screenshot({ clip: labelClip, scale: "css" });
      const coreLabel = await label();
      await nativeAction(page, () => clickMode(page, { position: {
        x: box.width / 2 + 299, y: box.height / 2 - 165,
      } }));
      // The server replies asynchronously. Wait for the new label before
      // closing and reopening the dialog to exercise the Extended list.
      await expect.poll(async () => Buffer.compare(coreLabel, await label()),
        { timeout: 25_000, message: "Extended nation set did not repaint" }).not.toBe(0);
      await nativeAction(page, () => clickMode(page, { position: {
        x: box.width / 2 - 393, y: box.height / 2 + 290,
      } }));
      await waitForNationPicker(page, false);
      await nativeAction(page, () => clickMode(page, { position: {
        x: box.width - 165, y: box.height - 24,
      } }));
      await waitForNationPicker(page);
      await page.screenshot({ path: test.info().outputPath(`freeciv-nation-extended-${density}.png`), scale: "css" });
      for (let attempt = 0; attempt < 3; attempt++) {
        const list = { x: box.x + box.width / 2 - 450, y: box.y + box.height / 2 - 265,
          width: 270, height: 480 };
        const before = await page.screenshot({ clip: list, scale: "css" });
        await page.mouse.move(box.x + box.width / 2 - 150, box.y + box.height / 2 - 228);
        await page.mouse.down();
        await page.mouse.move(box.x + box.width / 2 - 150, box.y + box.height / 2 + 174, { steps: 12 });
        await page.mouse.up();
        await page.mouse.move(box.x + box.width / 2 + 300, box.y + box.height / 2);
        await page.screenshot({ path: test.info().outputPath(`freeciv-nation-dragged-${density}-${attempt}.png`), scale: "css" });
        let scrollFailure: unknown;
        try {
          await expect.poll(async () => Buffer.compare(before,
            await page.screenshot({ clip: list, scale: "css" })), { timeout: 10_000 }).not.toBe(0);
        } catch (error) { scrollFailure = error; }
        // A subsequent Cancel must leave the modal and restore lobby clicks.
        await nativeAction(page, () => clickMode(page, { position: {
          x: box.width / 2 - 393, y: box.height / 2 + 290,
        } }));
        await waitForNationPicker(page, false);
        await page.screenshot({ path: test.info().outputPath(`freeciv-nation-cancelled-${density}-${attempt}.png`), scale: "css" });
        if (scrollFailure) throw scrollFailure;
        if (attempt < 2) {
          await nativeAction(page, () => clickMode(page, { position: {
            x: box.width - 165, y: box.height - 24,
          } }));
          await waitForNationPicker(page);
        }
      }
    });
    test("clicking the display captures the pointer with a visible Escape hint", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "trusted pointer lock regression targets Chromium");
      test.setTimeout(150_000);
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page, { pointerLock: true });
      await expect(page.getByTestId("kms-pointer-lock")).toHaveCount(0);
      await expect(page.getByRole("checkbox", { name: "Lock on click", exact: true })).toHaveCount(0);
      const captured = () => page.evaluate(() => document.pointerLockElement?.tagName ?? null);
      expect(await captured()).toBeNull();
      const box = await modeBox(page);
      // The initiating click must open Options before capture takes over.
      await clickMode(page, { position: await menuPosition(page, "options") });
      await expect.poll(captured).toBe("CANVAS");
      await expect(page.getByTestId("kms-pointer-hint")).toHaveText("Pointer captured · Press Esc to release");
      await page.getByTestId("kms-pointer-hint").screenshot({
        path: test.info().outputPath(`freeciv-pointer-capture-hint-${density}.png`), scale: "css",
      });
      await waitForPanel(page, box.width / 2 + 100, box.height / 2 + 100);
      await page.screenshot({ path: test.info().outputPath(`freeciv-click-to-capture-${density}.png`), scale: "css" });
      await expect(page.getByTestId("kms-pointer-hint")).toBeHidden({ timeout: 6_000 });
      await page.keyboard.press("Escape");
      await expect.poll(captured).toBeNull();
      await waitForPanel(page, box.width / 2 + 100, box.height / 2 + 100, false);
      await clickMode(page, { position: await menuPosition(page, "options") });
      await expect.poll(captured).toBe("CANVAS");
      await waitForPanel(page, box.width / 2 + 100, box.height / 2 + 100);
      await page.keyboard.press("Escape");
      await expect.poll(captured).toBeNull();
      // Touch input stays usable without trapping a device with no Escape key.
      const input = await page.context().newCDPSession(page);
      await input.send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 1 });
      const point = await menuPosition(page, "options");
      await input.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [
        { id: 1, x: box.x + point.x, y: box.y + point.y },
      ] });
      await input.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
      await waitForPanel(page, box.width / 2 + 100, box.height / 2 + 100);
      expect(await captured()).toBeNull();
      await input.send("Emulation.setTouchEmulationEnabled", { enabled: false });
      await input.detach();
    });
    test("pointer lock pans the map and preserves clicks", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "trusted pointer lock regression targets Chromium");
      test.setTimeout(240_000);
      await page.addInitScript(() => {
        (globalThis as any).__pointerTrace = [];
        const post = Worker.prototype.postMessage;
        Worker.prototype.postMessage = function (message: any, ...rest: any[]) {
          const records = message?.type === "input_event_batch_inject" ? message.records
            : message?.type === "input_event_inject" ? [message] : [];
          for (const event of records) {
            if (event.device === 1) (globalThis as any).__pointerTrace.push(event);
          }
          return Reflect.apply(post, this, [message, ...rest]);
        };
      });
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      await relaunch(page, "host");
      await expect.poll(() => terminalLines(page), { timeout: 60_000 })
        .toMatch(/has connected from (?:localhost|127\.0\.0\.1)/);
      const box = await modeBox(page);
      await waitForLobby(page);
      await clickMode(page, { position: { x: box.width - 50, y: box.height - 24 } });
      await expect.poll(() => terminalLines(page), { timeout: 60_000 }).toMatch(/rules the/);
      await showGame(page);
      await waitForGamePage(page);
      await canvas(page).focus();
      await page.keyboard.press("c");
      const terrain = async () => {
        const png = await page.screenshot({ scale: "css", clip: {
          x: box.x + box.width / 2 - 150, y: box.y + box.height / 2 - 100, width: 300, height: 200,
        } });
        return page.evaluate(async encoded => {
          const bitmap = await createImageBitmap(new Blob([
            Uint8Array.from(atob(encoded), c => c.charCodeAt(0)),
          ], { type: "image/png" }));
          const ctx = new OffscreenCanvas(300, 200).getContext("2d")!;
          ctx.drawImage(bitmap, 0, 0); bitmap.close();
          const pixels = ctx.getImageData(0, 0, 300, 200).data;
          let count = 0;
          for (let i = 0; i < pixels.length; i += 4) {
            if (Math.max(pixels[i], pixels[i + 1], pixels[i + 2]) > 16) count++;
          }
          return count;
        }, png.toString("base64"));
      };
      await expect.poll(terrain).toBeGreaterThan(5_000);
      await showGame(page, { pointerLock: true });
      // Capture on empty terrain: clicking the starting unit stack opens
      // Freeciv's unit picker, whose modal correctly disables edge scrolling.
      const capture = () => clickMode(page, { position: { x: 120, y: 80 } });
      const captured = () => page.evaluate(() => document.pointerLockElement?.tagName ?? null);
      expect(await captured()).toBeNull();
      let mouseX = box.x + 120;
      let mouseY = box.y + 80;
      await capture();
      await expect.poll(captured).toBe("CANVAS");
      await expect(page.getByTestId("kms-pointer-hint")).toBeVisible();
      const move = async (dx: number, dy: number) => {
        // Chromium derives movementX/Y from consecutive protocol positions,
        // while the page's clientX/Y stay frozen at the capture point.
        mouseX += dx; mouseY += dy;
        await page.mouse.move(mouseX, mouseY);
      };
      const status = await page.getByText(/\d+×\d+ · \d+ flips/).innerText();
      const [, width, height] = status.match(/(\d+)×(\d+)/)!.map(Number);
      const position = () => page.evaluate(({ width, height }) => {
        const events = (globalThis as any).__pointerTrace as { ev_type: number; code: number; value: number }[];
        // Decode the stable absolute-device range into the current scanout,
        // as the guest's cached evdev bounds do after a display mode change.
        return [width, height].map((extent, code) => {
          const value = events.filter(e => e.ev_type === 3 && e.code === code).at(-1)?.value;
          return value === undefined ? undefined : Math.floor(value * (extent - 1) / 65535);
        });
      }, { width, height });
      const scale = Math.min(box.width / width, box.height / height);
      // Native relative events must reach the last valid pixel, stay there
      // through overshoot, and reverse immediately in the same guest grid.
      await move(100_000, -100_000);
      await expect.poll(position).toEqual([width - 1, 0]);
      await move(-12 * scale, 0);
      await expect.poll(position).toEqual([width - 13, 0]);
      for (let i = 0; i < 3; i++) await move(1, 0);
      await expect.poll(position).toEqual([width - 13 + Math.round(3 / scale), 0]);
      // Move to the middle of the northern edge. Actual terrain disappearing
      // proves the unmodified SDL edge-scroll loop runs while the OS is locked.
      await move(-(width / 2) * scale, 0);
      await expect.poll(terrain, { timeout: 30_000 }).toBeLessThan(10);
      await move(0, 100 * scale);
      await page.keyboard.press("c");
      await expect.poll(terrain).toBeGreaterThan(5_000);
      // Click a real native widget at the integrated position. Browser client
      // coordinates remain frozen while locked and must not retarget the click.
      const [px, py] = await position();
      await move((10 - px!) * scale, (10 - py!) * scale);
      await page.mouse.down(); await page.mouse.up();
      await waitForOptions(page);
      await page.screenshot({ path: test.info().outputPath(`freeciv-pointer-lock-${density}.png`), scale: "css" });
      await page.keyboard.press("Escape");
      await expect.poll(captured).toBeNull();

      await waitForOptions(page, false);
      await clickMode(page, { position: { x: 16, y: 16 } });
      await waitForOptions(page);
      await page.keyboard.press("Escape");
      await waitForOptions(page, false);
      await capture();
      await expect.poll(captured).toBe("CANVAS");
      await page.mouse.down();
      // Leaving the pane must release capture and the guest's held button.
      await page.getByRole("button", { name: "Terminal", exact: true }).evaluate((button: HTMLButtonElement) => button.click());
      await expect.poll(captured).toBeNull();
      await page.mouse.up();
      await expect.poll(() => page.evaluate(() => (globalThis as any).__pointerTrace
        .filter((e: any) => e.ev_type === 1 && e.code === 272).map((e: any) => e.value).slice(-2)))
        .toEqual([1, 0]);
      await showGame(page, { pointerLock: true });
      await capture();
      await expect.poll(captured).toBe("CANVAS");
      await page.evaluate(() => window.dispatchEvent(new Event("blur")));
      await expect.poll(captured).toBeNull();

      // A denied browser capability must remain visible, not appear captured.
      await canvas(page).evaluate(node => Object.defineProperty(node, "requestPointerLock", {
        configurable: true, value: () => Promise.reject(new DOMException("Denied", "NotAllowedError")),
      }));
      try {
        await capture();
        await expect(page.getByRole("alert")).toContainText("Pointer lock was denied");
        expect(await captured()).toBeNull();
      } finally {
        await canvas(page).evaluate(node => { delete (node as any).requestPointerLock; });
      }
    });
    test("map navigation and orders keep accepting clicks", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "native map regression targets Chromium");
      test.setTimeout(180_000);
      page.setDefaultTimeout(15_000);
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      await relaunch(page, "host");
      await expect.poll(() => terminalLines(page), { timeout: 60_000 })
        .toMatch(/has connected from (?:localhost|127\.0\.0\.1)/);
      await showGame(page);
      const box = await modeBox(page);
      await waitForLobby(page);
      await clickMode(page, { position: { x: box.width - 50, y: box.height - 24 } });
      await expect.poll(() => terminalLines(page), { timeout: 60_000 }).toMatch(/rules the/);
      await showGame(page);
      await waitForGamePage(page);
      const command = async (value: string) => {
        await canvas(page).focus();
        await page.keyboard.press("Tab");
        await waitForChatInput(page);
        await page.keyboard.type(value, { delay: 20 });
        await page.keyboard.press("Enter", { delay: 100 });
      };
      const readUnits = async (name: string) => {
        await command(`/save ${name}`);
        await page.screenshot({ path: test.info().outputPath(`freeciv-${name}-${density}.png`), scale: "css" });
        const script = String.raw`
          /^\[player0\]/{human=1}
          /^\[/{if ($0 != "[player0]") human=0}
          human && /^u=/{
            sub(/^u=\{/, ""); n=split($0,h,",")
            for(i=1;i<=n;i++){gsub(/[^a-z_]/,"",h[i]); c[h[i]]=i}
            rows=1; next
          }
          rows && /^}/{rows=0; next}
          rows {print $(c["id"]), $(c["x"]), $(c["y"]), $(c["go"]),
                      $(c["goto_x"]), $(c["goto_y"]), $(c["orders_length"])}
        `;
        // The server writes saves on a background thread.
        const summary = await guestCommand(page,
          `save="$HOME/.freeciv/saves/${name}.sav"; attempts=0
           while [ ! -f "$save" ] && [ "$attempts" -lt 10 ]; do
             sleep 1; attempts=$((attempts + 1))
           done
           awk -F, '${script}' "$save"`);
        await showGame(page);
        expect(summary).toMatch(/^[0-9]+ /m);
        return summary;
      };
      await command("/set compresstype PLAIN");
      const before = await readUnits("controls-before");
      await showGame(page);
      await canvas(page).focus();
      await nativeAction(page, () => page.keyboard.press("c"));
      const mapCenter = { x: box.x + box.width / 2 - 250,
        y: box.y + box.height / 2 - 150, width: 500, height: 300 };
      const centerTerrainPixels = async () => {
        const png = await page.screenshot({ clip: mapCenter, scale: "css" });
        return page.evaluate(async encoded => {
          const bitmap = await createImageBitmap(new Blob([
            Uint8Array.from(atob(encoded), c => c.charCodeAt(0)),
          ], { type: "image/png" }));
          const sample = new OffscreenCanvas(500, 300).getContext("2d")!;
          sample.drawImage(bitmap, 0, 0);
          const pixels = sample.getImageData(0, 0, 500, 300).data;
          bitmap.close();
          let terrain = 0;
          for (let i = 0; i < pixels.length; i += 4) {
            if (pixels[i] + pixels[i + 1] + pixels[i + 2] > 30) terrain++;
          }
          return terrain;
        }, png.toString("base64"));
      };
      await expect.poll(centerTerrainPixels).toBeGreaterThan(5_000);
      // This overview point is far from the starting island. Observe the
      // map turn black, then C restore terrain: accepting a click alone
      // does not prove that minimap recentering actually worked.
      await clickMode(page, { button: "right", position: await nativePosition(page, 5, -125) });
      await expect.poll(centerTerrainPixels, { timeout: 10_000 }).toBeLessThan(10);
      await page.screenshot({ path: test.info().outputPath(`freeciv-minimap-pan-${density}.png`), scale: "css" });
      await canvas(page).focus();
      await page.keyboard.press("c");
      await expect.poll(centerTerrainPixels).toBeGreaterThan(5_000);
      for (let i = 0; i < 12; i++) {
        await clickMode(page, { button: "right", position: {
          x: box.width / 2 + (i % 2 ? -180 : 180), y: box.height / 2 - 60,
        } });
        await clickMode(page, { button: "right", position: await nativePosition(page, 50 + (i % 3) * 15, -65) });
        await canvas(page).focus();
        await page.keyboard.press("c");
        await clickMode(page, { position: { x: 16, y: 16 } });
        await waitForOptions(page);
        await page.keyboard.press("Escape");
        await waitForOptions(page, false);
        if (i % 3 === 0) await page.screenshot({ path: test.info().outputPath(`freeciv-navigation-${density}-${i}.png`), scale: "css" });
      }
      for (let i = 0; i < 3; i++) {
        await clickMode(page, { button: "right", delay: 750,
          position: { x: box.width / 2 + 64, y: box.height / 2 } });
        await page.screenshot({ path: test.info().outputPath(`freeciv-map-context-${density}-${i}.png`), scale: "css" });
        await page.keyboard.press("Escape");
        await clickMode(page, { position: { x: 16, y: 16 } });
        await waitForOptions(page);
        await page.keyboard.press("Escape");
        await waitForOptions(page, false);
      }
      // Mouse motion and Escape can remain live even if button state is
      // stranded. Interrupt a map gesture, then require an actual menu click.
      for (const release of ["pointercancel", "lostpointercapture", "blur"] as const) {
        await page.mouse.move(box.x + box.width / 2 + 180, box.y + box.height / 2 - 60);
        await page.mouse.down({ button: "right" });
        if (release === "blur") await page.evaluate(() => window.dispatchEvent(new Event("blur")));
        else await canvas(page).dispatchEvent(release, { pointerId: 1, pointerType: "mouse" });
        await page.mouse.up({ button: "right" });
        await clickMode(page, { position: { x: 16, y: 16 } });
        await waitForOptions(page);
        await page.keyboard.press("Escape");
        await waitForOptions(page, false);
      }
      const after = await readUnits("controls-after");
      expect(after).toBe(before); // Panning must not move units or assign routes.
      writeFileSync(test.info().outputPath(`freeciv-navigation-saves-${density}.txt`), `${before}\n${after}`);
      await canvas(page).focus();
      await nativeAction(page, () => page.keyboard.press("g"));
      for (let i = 0; i < 60; i++) {
        await page.mouse.move(box.x + 220 + (i % 20) * 40,
          box.y + 260 + Math.floor(i / 20) * 70);
      }
      await clickMode(page, { button: "left",
        position: { x: 50, y: box.height - 65 } });
      await clickMode(page, { button: "right",
        position: { x: box.width / 2 + 150, y: box.height / 2 - 50 } });
      expect(await readUnits("controls-preview")).toBe(before);
      await canvas(page).focus();
      await page.mouse.move(box.x + box.width / 2 + 220, box.y + box.height / 2 - 80);
      await page.keyboard.press("Escape");
      // A native chat/save round-trip is an input-consumption barrier.
      expect(await readUnits("controls-cancel")).toBe(before);
      await page.screenshot({ path: test.info().outputPath(`freeciv-goto-escape-${density}.png`), scale: "css" });
      // Escape cancels the pending destination, rather than opening Options.
      await waitForOptions(page, false);
      await clickMode(page, { position: {
        x: box.width / 2 + 220, y: box.height / 2 - 80,
      } });
      // A later selection click must not commit the cancelled destination.
      expect(await readUnits("controls-click")).toBe(before);

    });
    for (const inGame of [false, true]) {
      test(`quit ${inGame ? "an active game" : "the main menu"} returns to the shell`, async ({ page, browserName }) => {
        // Why: ordinary main-menu Quit is portable; retain the active-game scope.
        test.skip(inGame && browserName !== "chromium", "graphical lifecycle targets Chromium");
        test.setTimeout(180_000);
        if (inGame && density === 1) await armReplayCapture(page);
        await gotoMachine(page, "freeciv");
        await running(page);
        await showGame(page);
        await waitForMainMenu(page);
        if (inGame) {
          const box = await modeBox(page);
          await relaunch(page, "host");
          await expect.poll(() => terminalLines(page), { timeout: 60_000 })
            .toMatch(/has connected from (?:localhost|127\.0\.0\.1)/);
          await waitForLobby(page);
          await clickMode(page, { position: { x: box.width - 50, y: box.height - 24 } });
          await expect.poll(() => terminalLines(page), { timeout: 60_000 }).toMatch(/rules the/);
          await showGame(page);
          await waitForGamePage(page);
          // Observe actual map pixels before opening its options.
          await expect.poll(async () => (await page.screenshot({ clip: {
            x: box.x + 40, y: box.y + 60, width: 40, height: 30,
          } })).byteLength, { timeout: 30_000 }).toBeLessThan(300);
          if (density === 1) await markReplayCapture(page, "freeciv-early-map");
          // Open the visible game menu: Escape can first cancel a unit
          // action. Terrain can also satisfy a single warm-pixel check.
          await clickMode(page, { position: await nativePosition(page, 16, 16) });
          await waitForOptions(page);
          await page.screenshot({ path: test.info().outputPath(`freeciv-quit-options-${density}.png`), scale: "css" });
          // Click the native settings dialog's bottom Quit entry.
          await clickMode(page, { position: { x: box.width / 2, y: box.height / 2 + 171 } });
        } else {
          await clickMode(page, { position: await menuPosition(page, "quit") });
        }
        await page.screenshot({ path: test.info().outputPath(`freeciv-quit-after-${density}-${inGame}.png`), scale: "css" });
        // Require the actual display release and automatic terminal handoff.
        // A prompt in hidden xterm DOM is stale, and a background server can
        // also print after a prompt. Execute a real command in the launching
        // terminal to prove that its foreground job returned successfully.
        await expect(page.getByRole("button", { name: "Terminal", exact: true }))
          .toHaveAttribute("aria-current", "true", { timeout: 20_000 });
        await expect(canvas(page)).toHaveCount(0);
        await page.getByRole("tab", { name: inGame ? "TTY1" : "TTY2", exact: true }).click();
        const slot = page.locator(".kshell-terminal-slot:not([hidden])");
        await slot.locator(".xterm-screen").click();
        await page.keyboard.insertText('printf "FREECIV_EXIT=%s\\n" "$?"');
        await page.keyboard.press("Enter");
        await expect.poll(() => slot.locator(".xterm-rows").innerText()).toMatch(/FREECIV_EXIT=0/);
        const processes = await guestCommand(page,
          'for p in /proc/[0-9]*/cmdline; do tr "\\0" " " < "$p" 2>/dev/null; echo; done');
        expect(processes).not.toMatch(/\/usr\/libexec\/freeciv\/(?:client|server)\.wasm/);
      });
    }
    test("cursor rendering reuses the scene texture", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "graphical workload targets Chromium");
      test.setTimeout(240_000);
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      const box = await modeBox(page);
      await waitForPanel(page, box.width - 60, box.height - 60);
      await nativeAction(page, () => page.mouse.move(box.x + 160, box.y + 100));
      // Instrument the normal WebGL API in the GPU worker, without
      // replacing any guest or host rendering behavior. This probe counts
      // actual uploads and presentations, rather than inferring them from FPS.
      // J12, the cursor plane: on a kgpu display machine the GPU worker's
      // presenter composites the cursor into each frame it takes with
      // transferToImageBitmap, and the guest's GL uploads reach WebGL there
      // too, so this probe instruments that worker, not the kernel worker's
      // old presenter (its cursor putImageData and blitFramebuffer).
      // Freeciv's SDL cursor is a CPU (dumb buffer) plane, which the
      // presenter redraws at every vblank (crates/gpu-executor
      // presenter.rs), so a frame is not a cursor update: the old probe's
      // count of cursor presentations becomes the cursor's position in each
      // frame. The presenter sets three ivec4 uniforms per frame, uSrc,
      // uViewport and uCursorRect, in that order (host/src/kgpu
      // webgl2-backend.ts); the last one before the frame is taken is the
      // cursor plane's rectangle in mode pixels, its top left the pointer
      // less the cursor's hotspot. The program that is current when a frame
      // is taken is the presenter's.
      // KANDELO_FREECIV_PROBE_THROTTLE_MS is the perturbation that proves the
      // checks below can fail: the presenter keeps drawing the cursor where
      // it was until that many milliseconds have passed since it last moved.
      const throttleMs = Number(process.env.KANDELO_FREECIV_PROBE_THROTTLE_MS ?? 0);
      const workers = page.workers();
      const worker = workers.filter(worker => /gpu-worker/.test(worker.url())).at(-1);
      expect(worker, workers.map(worker => worker.url()).join("\n")).toBeTruthy();
      await worker!.evaluate((throttleMs) => {
        const state = {
          uploadBytes: 0, sceneUploadBytes: 0, texturesCreated: 0,
          presents: [] as number[], cursorFrames: [] as [number, number, number][],
        };
        (globalThis as any).__freecivRenderProbe = state;
        const proto = WebGL2RenderingContext.prototype;
        let current: unknown = null;
        let presenter: unknown = null;
        let vec4Calls = 0;
        let lastVec4: number[] = [];
        let shown: [number, number] | null = null;
        let shownAt = 0;
        const use = proto.useProgram;
        proto.useProgram = function (this: WebGL2RenderingContext, program: WebGLProgram | null) {
          current = program; vec4Calls = 0;
          return use.call(this, program);
        };
        const vec4 = proto.uniform4iv;
        proto.uniform4iv = function (this: WebGL2RenderingContext, ...args: unknown[]) {
          if (presenter !== null && current === presenter && ++vec4Calls === 3 && throttleMs > 0) {
            const rect = Array.from(args[1] as Int32Array);
            const now = performance.now();
            if (shown === null || now - shownAt >= throttleMs) { shown = [rect[0]!, rect[1]!]; shownAt = now; }
            args[1] = Int32Array.of(shown[0], shown[1], rect[2]!, rect[3]!);
          }
          lastVec4 = Array.from(args[1] as Int32Array);
          return Reflect.apply(vec4, this, args);
        };
        const take = OffscreenCanvas.prototype.transferToImageBitmap;
        OffscreenCanvas.prototype.transferToImageBitmap = function (this: OffscreenCanvas) {
          const time = performance.timeOrigin + performance.now();
          state.presents.push(time);
          if (presenter === null) presenter = current;
          else if (current === presenter) state.cursorFrames.push([time, lastVec4[0]!, lastVec4[1]!]);
          return take.call(this);
        };
        const upload = proto.texSubImage2D;
        proto.texSubImage2D = function (this: WebGL2RenderingContext, ...args: unknown[]) {
          if (typeof args[4] === "number" && typeof args[5] === "number") {
            const bytes = args[4] * args[5] * 4;
            state.uploadBytes += bytes;
            if (args[4] > 256) state.sceneUploadBytes += bytes;
          }
          return Reflect.apply(upload, this, args);
        };
        const create = proto.createTexture;
        proto.createTexture = function () {
          state.texturesCreated++;
          return create.call(this);
        };
      }, throttleMs);
      const { mode: sweepMode } = await kmsGeometry(page);
      const toMode = (client: { x: number; y: number }) => ({
        x: (client.x - box.x) * sweepMode.width / box.width,
        y: (client.y - box.y) * sweepMode.height / box.height,
      });
      const sweepPoint = (i: number) => ({ x: box.x + 160 + (i % 60) * 4, y: box.y + 100 + Math.floor(i / 60) * 40 });
      const sweepEndMode = toMode(sweepPoint(119));
      const sweepEndBefore = await cursorSquare(page, sweepEndMode);
      // Feed the same two-second sweep at browser animation-frame cadence
      // on each build. Keep these instrumented counts separate from claims
      // about uninstrumented input latency or general Kandelo performance.
      const start = await page.evaluate(() => performance.timeOrigin + performance.now());
      const sent: number[] = [];
      for (let i = 0; i < 120; i++) {
        sent.push(await page.evaluate(() => performance.timeOrigin + performance.now()));
        const point = sweepPoint(i);
        await page.mouse.move(point.x, point.y);
        await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => resolve())));
      }
      const end = await page.evaluate(() => performance.timeOrigin + performance.now());
      // The sweep's last motion reached the screen: its arrow is there.
      const sweepTip = await arrowTipAt(page, sweepEndMode, sweepEndBefore);
      const frames = await worker!.evaluate(() =>
        (globalThis as any).__freecivRenderProbe.cursorFrames as [number, number, number][]);
      // The hotspot: where the cursor plane rests once the last motion has
      // been drawn, against the last point's mode pixel.
      const rest = frames.at(-1)!;
      const hotspot = { x: sweepEndMode.x - rest[1], y: sweepEndMode.y - rest[2] };
      // For each motion, the first frame at or after its send that draws the
      // cursor at that motion's point. Neighbouring points are 4 CSS pixels
      // (3 or more mode pixels) apart, so a 1.5 mode pixel match names one.
      const latencies: number[] = [];
      for (let i = 0; i < sent.length; i++) {
        const target = toMode(sweepPoint(i));
        const hit = frames.find(([time, x, y]) => time >= sent[i]!
          && Math.abs(x + hotspot.x - target.x) <= 1.5 && Math.abs(y + hotspot.y - target.y) <= 1.5);
        if (hit) latencies.push(hit[0] - sent[i]!);
      }
      latencies.sort((a, b) => a - b);
      const metrics = await worker!.evaluate(({ start, end }) => {
        const state = (globalThis as any).__freecivRenderProbe;
        const times = (state.presents as number[]).filter(time => time >= start && time <= end);
        const gaps = times.slice(1).map((time, i) => time - times[i]).sort((a, b) => a - b);
        const positions = new Set((state.cursorFrames as [number, number, number][])
          .filter(([time]) => time >= start && time <= end).map(([, x, y]) => `${x},${y}`));
        return {
          uploadBytes: state.uploadBytes, sceneUploadBytes: state.sceneUploadBytes,
          texturesCreated: state.texturesCreated, frames: times.length, cursorPositions: positions.size,
          elapsedMs: end - start, frameGapP50Ms: gaps[Math.floor(gaps.length * 0.5)] ?? null,
          frameGapP95Ms: gaps[Math.floor(gaps.length * 0.95)] ?? null,
          frameGapMaxMs: gaps.at(-1) ?? null,
        };
      }, { start, end });
      const cursor = {
        motions: sent.length, reached: latencies.length, hotspot,
        motionToCursorP50Ms: latencies[Math.floor(latencies.length * 0.5)] ?? null,
        motionToCursorP95Ms: latencies[Math.floor(latencies.length * 0.95)] ?? null,
      };
      const label = process.env.KANDELO_FREECIV_PROBE ?? "regression";
      // Serial Playwright mouse.move calls wait for browser input acks and
      // can themselves cap the first phase near 30 Hz. Feed a second sweep
      // at browser RAF cadence without waiting for each ack to distinguish
      // the renderer's pacing from that automation limit.
      await worker!.evaluate(() => {
        const state = (globalThis as any).__freecivRenderProbe;
        state.uploadBytes = state.sceneUploadBytes = state.texturesCreated = 0;
        state.presents = []; state.cursorFrames = [];
      });
      const input = await page.context().newCDPSession(page);
      const deliveries: Promise<unknown>[] = [];
      await page.exposeFunction("freecivProbeMove", (x: number, y: number) => {
        deliveries.push(input.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y }));
      });
      const pacedStart = await page.evaluate(() => performance.timeOrigin + performance.now());
      await page.evaluate(async ({ x, y }) => {
        for (let i = 0; i < 120; i++) {
          void (globalThis as any).freecivProbeMove(x + 160 + (i % 60) * 4,
            y + 100 + Math.floor(i / 60) * 40);
          await new Promise<void>(resolve => requestAnimationFrame(() => resolve()));
        }
      }, box);
      await Promise.all(deliveries);
      const pacedEnd = await page.evaluate(() => performance.timeOrigin + performance.now());
      const paced = await worker!.evaluate(({ start, end }) => {
        const state = (globalThis as any).__freecivRenderProbe;
        const times = (state.presents as number[]).filter(time => time >= start && time <= end);
        const gaps = times.slice(1).map((time, i) => time - times[i]).sort((a, b) => a - b);
        const positions = new Set((state.cursorFrames as [number, number, number][])
          .filter(([time]) => time >= start && time <= end).map(([, x, y]) => `${x},${y}`));
        return { uploadBytes: state.uploadBytes, texturesCreated: state.texturesCreated,
          frames: times.length, cursorPositions: positions.size, elapsedMs: end - start,
          frameGapP50Ms: gaps[Math.floor(gaps.length * 0.5)] ?? null,
          frameGapP95Ms: gaps[Math.floor(gaps.length * 0.95)] ?? null,
          frameGapMaxMs: gaps.at(-1) ?? null };
      }, { start: pacedStart, end: pacedEnd });
      await input.detach();
      // A third phase sends a burst, then opens Options through normal
      // input. Seeing that dialog proves the queued motion was consumed.
      // This end-to-end measure includes Playwright and screenshot sampling.
      await worker!.evaluate(() => {
        const state = (globalThis as any).__freecivRenderProbe;
        state.uploadBytes = state.sceneUploadBytes = state.texturesCreated = 0;
        state.presents = []; state.cursorFrames = [];
      });
      const center = { x: box.x + box.width / 2 - 40, y: box.y + box.height / 2 - 20,
        width: 80, height: 40 };
      const beforeDialog = await page.screenshot({ clip: center, scale: "css" });
      const burstStart = Date.now();
      for (let i = 0; i < 120; i++) {
        await page.mouse.move(box.x + 160 + (i % 60) * 4, box.y + 100 + Math.floor(i / 60) * 40);
      }
      await clickMode(page, { position: await menuPosition(page, "options") });
      await expect.poll(async () => Buffer.compare(beforeDialog,
        await page.screenshot({ clip: center, scale: "css" })), { timeout: 60_000 }).not.toBe(0);
      const burstMs = Date.now() - burstStart;
      const burst = await worker!.evaluate(() => {
        const state = (globalThis as any).__freecivRenderProbe;
        return { uploadBytes: state.uploadBytes, sceneUploadBytes: state.sceneUploadBytes,
          texturesCreated: state.texturesCreated, frames: state.presents.length };
      });
      const archiveModule = await (await page.request.get(
        "/@id/__x00__kandelo-source-only-asset:programs%2Fwasm32%2Ffreeciv-browser-bundle%2Ffreeciv.zip?import",
      )).text();
      const result = { ...metrics, cursor, throttleMs, paced, burst: { ...burst, observedMs: burstMs },
        density, browser: page.context().browser()!.version(), viewport: page.viewportSize(),
        archive: archiveModule.match(/export default "([^"]+)"/)?.[1] };
      writeFileSync(test.info().outputPath(`freeciv-render-${label}-${density}.json`), JSON.stringify(result, null, 2));
      console.log(`Cursor rendering ${label} ${density}x: ${JSON.stringify(result)}`);
      if (label !== "before") {
        // The cursor followed the sweep: it was drawn at most of the
        // motions' own points, each soon after its motion was sent. Motions
        // arrive about every 30 ms (each waits for an input ack and a
        // browser frame), slower than vblank, so the presenter has a frame
        // for each; 80% leaves room for the host coalescing a pair. The
        // median motion-to-cursor time is bounded at four 60 Hz vblanks.
        expect(cursor.reached / cursor.motions, JSON.stringify(cursor)).toBeGreaterThanOrEqual(0.8);
        expect(cursor.motionToCursorP50Ms!, JSON.stringify(cursor)).toBeLessThanOrEqual(67);
        expect(metrics.sceneUploadBytes).toBe(0);
        expect(metrics.texturesCreated).toBe(0);
        expect(Math.hypot(sweepTip.x, sweepTip.y), JSON.stringify(sweepTip)).toBeLessThan(4);
      }
    });
    test("game cursor and unit panel remain readable", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "graphical acceptance targets Chromium");
      test.setTimeout(240_000);
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      await relaunch(page, "host");
      await expect.poll(() => terminalLines(page), { timeout: 90_000 })
        .toMatch(/has connected from (?:localhost|127\.0\.0\.1)/);
      const box = await modeBox(page);
      await waitForLobby(page);
      await clickMode(page, { position: { x: box.width - 50, y: box.height - 24 } });
      await expect.poll(() => terminalLines(page), { timeout: 90_000 }).toMatch(/rules the/);
      await showGame(page);
      // The server announces players before the client has replaced its
      // lobby with the map. Observe that actual scene transition first.
      await waitForGamePage(page);
      // The uncharted top-left is stable black. Browser screenshots omit
      // the OS pointer: changed pixels here prove a guest-rendered cursor.
      const clip = { x: box.x + 60, y: box.y + 80, width: 30, height: 35 };
      const cursorPixels = async () => {
        const png = await page.screenshot({ clip, scale: "css" });
        return page.evaluate(async encoded => {
          const bitmap = await createImageBitmap(new Blob([
            Uint8Array.from(atob(encoded), c => c.charCodeAt(0)),
          ], { type: "image/png" }));
          const context = new OffscreenCanvas(30, 35).getContext("2d")!;
          context.drawImage(bitmap, 0, 0);
          const pixels = context.getImageData(0, 0, 30, 35).data;
          bitmap.close();
          let lit = 0;
          for (let i = 0; i < pixels.length; i += 4) {
            // Brave's canvas privacy protection can perturb black by a
            // low bit; count visible ink rather than exact nonzero bytes.
            if (Math.max(pixels[i], pixels[i + 1], pixels[i + 2]) > 16) lit++;
          }
          return lit;
        }, png.toString("base64"));
      };
      await page.mouse.move(box.x + 120, box.y + 80);
      await expect.poll(cursorPixels, { timeout: 15_000 }).toBe(0);
      // Bitmap controls must keep their CSS size too. This point lies in
      // the minimap toolbar at 1x; a font-only DPI fix leaves it black at 2x.
      const toolbarPoint = await nativePosition(page, 180, -40);
      await waitForPanel(page, toolbarPoint.x, toolbarPoint.y);
      await page.screenshot({ path: test.info().outputPath(`freeciv-minimap-${density}.png`), scale: "css", clip: {
        x: box.x, y: box.y + box.height - 240, width: 330, height: 240,
      } });
      await page.mouse.move(clip.x, clip.y);
      await expect.poll(cursorPixels, { timeout: 15_000 }).toBeGreaterThan(10);
      await page.screenshot({ path: test.info().outputPath(`freeciv-cursor-game-${density}.png`), scale: "css" });
      await page.mouse.move(box.x + box.width - 0.1, box.y + 80);
      await page.getByRole("button", { name: "Terminal", exact: true }).click();
      await showGame(page);
      await page.mouse.move(clip.x, clip.y);
      await expect.poll(cursorPixels, { timeout: 15_000 }).toBeGreaterThan(10);

      await page.mouse.move(box.x + 120, box.y + 80);
      await expect.poll(cursorPixels, { timeout: 15_000 }).toBe(0);
      // SDL pointer coordinates and raw DRM image origins have different
      // semantics. Freeciv's shipped color sprites use a (16,16) hotspot.
      // Changing shape without moving the mouse must preserve its target.
      // J12, the cursor plane: the cursor is composited into the sink canvas
      // by the GPU worker, so the kernel worker's cursor putImageData, whose
      // arguments gave the image's origin, no longer runs. The image is read
      // from the sink's pixels around the target (cursorSquare) instead.
      // The arrow's hotspot is its tip, so its tip is at the target (the
      // former origin check at (600, 160)). The goto cursor
      // (misc/cursors.spec, cursor.goto0-5) is a ring about 30 pixels
      // across, centred in its 32 x 32 image, whose hotspot is that centre:
      // placed by its hotspot, the ring changes pixels in all four diagonal
      // corners around the target (the former origin check at (584, 144));
      // placed by its image origin, it would leave the three corners above
      // or left of the target untouched. Freeciv's own goto overlay is the
      // path from the unit to the hovered tile (one line, from below) and a
      // turn label: neither is a ring, and either adds pixels to only one or
      // two corners. So each corner counts only pixels on the ring's circle
      // (8 to 17 mode pixels from the target), and the four counts must
      // agree within a factor of 2.5, as a centred ring's do (1x: 42, 42,
      // 44, 48), where an overlay line through one corner would leave the
      // others short.
      const target = { x: 600, y: 160 };
      const targetClient = await modeClient(page, target);
      const withoutCursor = await cursorSquare(page, target);
      const tipNear = (tip: { x: number; y: number }) => Math.abs(tip.x) <= 1.5 && Math.abs(tip.y) <= 1.5;
      /** Changed pixels in each diagonal corner box, 6 to 15 mode pixels
       * from the target on both axes. */
      const corners = async () => {
        const changes = cursorChanges(withoutCursor, await cursorSquare(page, target));
        const inBox = (sx: number, sy: number) => changes.filter(([x, y]) =>
          sx * x >= 6 && sx * x <= 15 && sy * y >= 6 && sy * y <= 15
          && Math.hypot(x, y) >= 8 && Math.hypot(x, y) <= 17).length;
        return [inBox(-1, -1), inBox(1, -1), inBox(-1, 1), inBox(1, 1)];
      };
      await page.mouse.move(targetClient.x, targetClient.y);
      const arrow = await arrowTipAt(page, target, withoutCursor);
      expect(tipNear(arrow), JSON.stringify(arrow)).toBe(true);
      await canvas(page).focus();
      await page.keyboard.press("g");
      let ring: number[] = [];
      await expect.poll(async () => {
        ring = await corners();
        return Math.min(...ring) > 0 && Math.max(...ring) <= 2.5 * Math.min(...ring);
      }, { timeout: 15_000 }).toBe(true);
      console.log(`Goto cursor corners ${density}x: ${JSON.stringify(ring)}`);
      await page.screenshot({ path: test.info().outputPath(`freeciv-color-cursor-${density}.png`), scale: "css" });
      await page.keyboard.press("Escape");
      // Back to the arrow at the same target: nothing above or left of it.
      await expect.poll(async () => (await corners())[0], { timeout: 15_000 }).toBe(0);
      const restored = await arrowTipAt(page, target, withoutCursor);
      expect(tipNear(restored), JSON.stringify(restored)).toBe(true);

      // Unmodified theme fonts and artwork must fit the unit panel together;
      // its text rows must remain separate at the shared display scale.
      const panel = await page.screenshot({ scale: "css", clip: {
        x: box.x + box.width - 260, y: box.y + box.height - 350, width: 260, height: 350,
      } });
      const metrics = await page.evaluate(async encoded => {
        const bitmap = await createImageBitmap(new Blob([
          Uint8Array.from(atob(encoded), c => c.charCodeAt(0)),
        ], { type: "image/png" }));
        const context = new OffscreenCanvas(260, 350).getContext("2d")!;
        context.drawImage(bitmap, 0, 0);
        const pixels = context.getImageData(0, 0, 260, 350).data;
        bitmap.close();
        const warm = (x: number, y: number) => {
          const i = (y * 260 + x) * 4;
          return pixels[i] > 160 && pixels[i + 1] > 140 && pixels[i + 2] > 110;
        };
        let top = 350;
        for (let y = 0; y < 350; y++) if (warm(254, y)) { top = y; break; }
        const bands: number[] = [];
        let inBand = false;
        for (let y = top + 4; y < 340; y++) {
          let dark = 0;
          for (let x = 120; x < 245; x++) {
            const i = (y * 260 + x) * 4;
            if (pixels[i] < 110 && pixels[i + 1] < 110 && pixels[i + 2] < 110) dark++;
          }
          if (dark >= 4) {
            if (!inBand) bands.push(0);
            bands[bands.length - 1]++;
            inBand = true;
          } else inBand = false;
        }
        return { height: 350 - top, bands };
      }, panel.toString("base64"));
      console.log(`Unit panel ${density}x: ${JSON.stringify(metrics)}`);
      expect(metrics.height).toBeGreaterThanOrEqual(120);
      expect(metrics.bands.length).toBeGreaterThanOrEqual(4);
      // At the default 10-point setting a merged pair of text rows would
      // span more than 20 CSS pixels, at either native display density.
      expect(Math.max(...metrics.bands)).toBeLessThanOrEqual(20);
      await page.screenshot({ path: test.info().outputPath(`freeciv-unit-panel-${density}.png`), scale: "css", clip: {
        x: box.x + box.width - 260, y: box.y + box.height - 350, width: 260, height: 350,
      } });
      // Exercise the actual unit-cycle and end-turn controls shown to users.
      const unitClip = { x: box.x + box.width - 180, y: box.y + box.height - 145,
        width: 170, height: 80 };
      await page.mouse.move(box.x + 250, box.y + 100);
      const firstUnit = await page.screenshot({ clip: unitClip, scale: "css" });
      await canvas(page).focus();
      await nativeAction(page, () => page.keyboard.press("w"));
      await expect.poll(async () => Buffer.compare(firstUnit,
        await page.screenshot({ clip: unitClip, scale: "css" }))).not.toBe(0);
      const header = { x: box.x + 300, y: box.y + 3, width: 700, height: 18 };
      for (const endTurn of [
        async () => clickMode(page, { position: await nativePosition(page, 168, -118) }),
        () => page.keyboard.press("Shift+Enter", { delay: 100 }),
      ]) {
        const beforeTurn = await page.screenshot({ clip: header, scale: "css" });
        await nativeAction(page, endTurn);
        await expect.poll(async () => Buffer.compare(beforeTurn,
          await page.screenshot({ clip: header, scale: "css" })), { timeout: 30_000 }).not.toBe(0);
      }

    });
    test("screen resolution choices resize the game and retain working controls", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "graphical acceptance targets Chromium");
      test.setTimeout(240_000);
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      await expect(page.getByText("960×540", { exact: false })).toBeVisible();
      const click = async (x: number, y: number) => nativeAction(page,
        async () => clickMode(page, { position: await nativePosition(page, x, y) }));
      const titlebar = async (width: number, height: number, y: number, visible = true) => {
        const box = await modeBox(page);
        await waitForTitlebar(page, -15 * box.width / width,
          y * box.height / height, visible, 50 * box.width / width);
      };
      const closeOptions = async (width: number, height: number) => {
        await page.keyboard.press("Escape", { delay: 100 });
        await titlebar(width, height, -148);
        await page.keyboard.press("Escape", { delay: 100 });
        await titlebar(width, height, -148, false);
      };
      const openInterface = async (width: number, height: number, inGame = false) => {
        await click(inGame ? 16 : width - 100, inGame ? 16 : height - 55);
        await titlebar(width, height, -148);
        await click(width / 2, height / 2 - 96); // Local options.
        await titlebar(width, height, -133);
        await click(width / 2, height / 2 + 9); // Interface.
        await titlebar(width, height, -178);
        const box = await modeBox(page);
        const thumb = await nativePosition(page, width / 2 + 233, height / 2 - 91);
        const bottom = await nativePosition(page, width / 2 + 233, height / 2 + 137);
        // Wait for the actual resolution field's long horizontal border,
        // rather than an intermediate frame halfway through the drag.
        await page.mouse.move(box.x + thumb.x, box.y + thumb.y);
        await page.mouse.down();
        await page.mouse.move(box.x + bottom.x, box.y + bottom.y, { steps: 30 });
        await page.mouse.up();
        await expect.poll(async () => {
          const png = await page.screenshot({ scale: "css", clip: {
            x: box.x + (width / 2 + 105) * box.width / width,
            y: box.y + (height / 2 + 70) * box.height / height,
            width: 105 * box.width / width, height: 25 * box.height / height,
          } });
          return page.evaluate(async encoded => {
            const bitmap = await createImageBitmap(new Blob([
              Uint8Array.from(atob(encoded), c => c.charCodeAt(0)),
            ], { type: "image/png" }));
            const ctx = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!;
            ctx.drawImage(bitmap, 0, 0);
            const { width, height } = bitmap;
            bitmap.close();
            const pixels = ctx.getImageData(0, 0, width, height).data;
            for (let y = 0; y < height; y++) {
              let dark = 0;
              for (let x = 0; x < width; x++) {
                const i = (y * width + x) * 4;
                if (Math.max(pixels[i], pixels[i + 1], pixels[i + 2]) < 140) dark++;
              }
              if (dark > width * 0.8) return true;
            }
            return false;
          }, png.toString("base64"));
        }).toBe(true);
      };
      await openInterface(960, 540);
      const choicesClip = { x: 880, y: 220, width: 130, height: 200 };
      const beforeChoices = await page.screenshot({ scale: "css", clip: choicesClip });
      await click(635, 353); // Screen resolution dropdown.
      await expect.poll(async () => Buffer.compare(beforeChoices,
        await page.screenshot({ scale: "css", clip: choicesClip }))).not.toBe(0);
      await page.screenshot({ path: test.info().outputPath(`freeciv-resolution-choices-${density}.png`), scale: "css" });
      // This viewport adds a preferred 960x594 mode to the 17 standard
      // modes. SDL sorts them largest first in rows of 15 guest pixels.
      await click(635, 321); // 800x600.
      await click(691, 92); // Apply through the native titlebar checkmark.
      await expect(page.getByText("800×600", { exact: false })).toBeVisible({ timeout: 30_000 });
      await page.screenshot({ path: test.info().outputPath(`freeciv-resolution-800-${density}.png`), scale: "css" });
      // Apply returns to the category picker. Leave both option levels
      // before exercising the relocated main-menu button.
      await closeOptions(800, 600);
      // Reopen settings after the aspect change: this proves pointer
      // coordinates, hit testing and the resized window agree.
      await openInterface(800, 600);
      await click(555, 383);
      await click(555, 291); // 1280x720, row index 12, menu top at 104.
      await click(611, 122);
      await expect(page.getByText("1280×720", { exact: false })).toBeVisible({ timeout: 30_000 });
      await page.screenshot({ path: test.info().outputPath(`freeciv-resolution-1280-${density}.png`), scale: "css" });
      await closeOptions(1280, 720);
      await click(1180, 665); // Options remains clickable at the new mode.
      const box = await modeBox(page);
      await waitForPanel(page, box.width / 2 + 50, box.height / 2 + 50);
      await click(640, 358); // Save Local Options.
      const settings = await guestCommand(page,
        'grep "gui_sdl2_screen" "$HOME/.freeciv/freeciv-client-rc-3.2"');
      expect(settings).toMatch(/1280/);
      expect(settings).toMatch(/720/);
      await showGame(page);
      await relaunch(page, "local");
      await showGame(page);
      await expect(page.getByText("1280×720", { exact: false })).toBeVisible({ timeout: 30_000 });
      const restoredMenu = await nativePosition(page, 1250, 690);
      await waitForPanel(page, restoredMenu.x, restoredMenu.y);
      await page.screenshot({ path: test.info().outputPath(`freeciv-resolution-restored-${density}.png`), scale: "css" });
      // Start an actual game at the saved mode, then change resolution
      // while its map and unit panels are live.
      await relaunch(page, "host");
      await expect.poll(() => terminalLines(page), { timeout: 60_000 })
        .toMatch(/has connected from (?:localhost|127\.0\.0\.1)/);
      await showGame(page);
      const lobby = await modeBox(page);
      await waitForLobby(page);
      await clickMode(page, { position: { x: lobby.width - 50, y: lobby.height - 24 } });
      await expect.poll(() => terminalLines(page), { timeout: 60_000 }).toMatch(/rules the/);
      await showGame(page);
      // The server announces players before the client replaces the lobby.
      await waitForGamePage(page);
      await openInterface(1280, 720, true);
      await click(795, 443);
      await click(795, 396); // 960x540, row index 15, menu top at 164.
      await click(851, 182);
      await expect(page.getByText("960×540", { exact: false })).toBeVisible({ timeout: 30_000 });
      await closeOptions(960, 540);
      await click(16, 16);
      await titlebar(960, 540, -148);
      await page.keyboard.press("Escape", { delay: 100 });
      await page.screenshot({ path: test.info().outputPath(`freeciv-resolution-game-${density}.png`), scale: "css" });

    });
    test("font settings accept typed digits", async ({ page, browserName }) => {
      test.skip(browserName !== "chromium", "graphical acceptance targets Chromium");
      test.setTimeout(240_000);
      await gotoMachine(page, "freeciv");
      await running(page);
      await showGame(page);
      const display = await modeBox(page);
      expect(display).not.toBeNull();
      expect(await page.evaluate(() => devicePixelRatio)).toBe(density);
      // The virtual monitor stays readable at both physical densities; fonts
      // and bitmap widgets use the same unmodified guest coordinate grid.
      await expect(page.getByText(`960×540`, { exact: false })).toBeVisible();
      // A narrow menu here would mean text shrank with device density.
      await waitForPanel(page, display!.width - 60, display!.height - 60);
      await page.screenshot({ path: test.info().outputPath(`freeciv-density-${density}.png`), scale: "css" });
      // Options is the second entry from the bottom of Freeciv's menu.
      await nativeAction(page, async () => clickMode(page, { position: await menuPosition(page, "options") }));
      await waitForPanel(page, display!.width / 2 + 100, display!.height / 2 + 100);
      await page.screenshot({ path: test.info().outputPath(`freeciv-options-${density}.png`), scale: "css" });
      await nativeAction(page, () => clickMode(page, { position: {
        x: display!.width / 2, y: display!.height / 2 - 144,
      } }));
      await waitForPanel(page, display!.width / 2 - 145, display!.height / 2, false);
      await page.screenshot({ path: test.info().outputPath(`freeciv-categories-${density}.png`), scale: "css" });
      await nativeAction(page, () => clickMode(page, { position: {
        x: display!.width / 2, y: display!.height / 2 + 149,
      } }));
      await waitForPanel(page, display!.width / 2 - 200, display!.height / 2);
      await page.screenshot({ path: test.info().outputPath(`freeciv-fonts-${density}.png`), scale: "css" });
      // Drag away and back before editing. SDL mouse-state reads and
      // events must use the same guest display coordinates.
      const title = { x: display!.x + display!.width / 2,
        y: display!.y + display!.height / 2 - 131 };
      for (const [from, to] of [
        [title, { x: title.x + 30, y: title.y + 20 }],
        [{ x: title.x + 30, y: title.y + 20 }, title],
      ]) {
        await nativeAction(page, async () => {
          await page.mouse.move(from.x, from.y);
          await page.mouse.down();
          await page.mouse.move(to.x, to.y, { steps: 3 });
          await page.mouse.up();
        });
        await waitForPanel(page, display!.width / 2 - 220,
          display!.height / 2 - 146, to.x === title.x);
      }
      // A cancelled/capture-lost gesture or leaving the browser must end a
      // native drag even though no DOM pointerup reaches the canvas.
      const content = { x: display!.x + display!.width / 2 - 100,
        y: display!.y + display!.height / 2 - 50, width: 100, height: 60 };
      for (const release of ["pointercancel", "lostpointercapture", "blur"] as const) {
        const original = await page.screenshot({ clip: content, scale: "css" });
        await page.mouse.move(title.x, title.y);
        await page.mouse.down();
        if (release === "blur") await page.evaluate(() => window.dispatchEvent(new Event("blur")));
        else await canvas(page).dispatchEvent(release, { pointerId: 1, pointerType: "mouse" });
        await nativeAction(page, () => page.mouse.move(title.x + 130, title.y + 75, { steps: 4 }));
        await expect.poll(async () => Buffer.compare(original,
          await page.screenshot({ clip: content, scale: "css" }))).toBe(0);
        await page.mouse.up();
      }
      const fieldX = display!.width / 2 + 150;
      await nativeAction(page, () => clickMode(page, { position: {
        x: fieldX, y: display!.height / 2 + 37,
      } })); // Disable theme size so the custom base size takes effect.
      await nativeAction(page, () => clickMode(page, { position: {
        x: fieldX, y: display!.height / 2 + 80,
      } }));
      await nativeAction(page, async () => {
        await page.keyboard.press("End");
        await page.keyboard.press("Backspace", { delay: 100 });
        await page.keyboard.press("Backspace", { delay: 100 });
        await page.keyboard.type("14", { delay: 100 });
        await page.keyboard.press("Enter", { delay: 100 });
      });
      await page.screenshot({ path: test.info().outputPath(`freeciv-font-edited-${density}.png`), scale: "css" });
      await page.screenshot({ path: test.info().outputPath(`freeciv-font-setting-${density}.png`), scale: "css", clip: {
        x: display!.x + display!.width / 2 - 200,
        y: display!.y + display!.height / 2 - 125,
        width: 400, height: 250,
      } });
      // Apply through Freeciv's green check in the native title bar.
      await nativeAction(page, () => clickMode(page, { position: {
        x: display!.width / 2 + 174,
        y: display!.height / 2 - 131,
      } }));
      await waitForPanel(page, display!.width / 2 - 200, display!.height / 2, false);
      await nativeAction(page, () => page.keyboard.press("Escape", { delay: 100 }));
      await waitForPanel(page, display!.width / 2 - 100, display!.height / 2);
      await nativeAction(page, () => clickMode(page, { position: {
        x: display!.width / 2, y: display!.height / 2 - 3,
      } })); // Save Local Options.
      const settings = await guestCommand(page,
        'grep "gui_sdl2_.*font_size" "$HOME/.freeciv/freeciv-client-rc-3.2"');
      expect(settings).toMatch(/gui_sdl2_font_size\s*=\s*14\b/);
      expect(settings).toMatch(/gui_sdl2_use_theme_font_size\s*=\s*false/i);
      await showGame(page);
      await relaunch(page, "local");
      await showGame(page);
      await waitForPanel(page, display!.width - 60, display!.height - 60);
      await page.screenshot({ path: test.info().outputPath(`freeciv-custom-font-${density}.png`), scale: "css" });
    });
  });
}
