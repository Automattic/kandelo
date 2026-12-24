import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoMachine, waitForMachineBootInput } from "./support/kandelo-machine";
import { setInternalsOpen } from "./support/dock";
import { typePhysicalText } from "./support/physical-typing";
import { attachProcs } from "./support/procs-evidence";
import { expectMachineProgramExit } from "./support/machine-program-exit";

// The LXDE activity, used the way a person uses it: real pointer and key
// events on the display, and results read back from files the guest programs
// wrote. The programs are upstream's, so nothing here reaches into them.
test.use({ headless: true, deviceScaleFactor: 1, viewport: { width: 1440, height: 1000 } });

const display = (page: Page) => page.locator(".kmachine-primary-slot:not(.is-hidden) .kmodeset-canvas").first();

/** A point on the panel, which is 26 pixels high at the bottom of the
 * display. Positions from the left are those of upstream's default panel;
 * a negative x counts from the right edge. */
type PanelItem = { x: number };
const PANEL = {
  menu: { x: 17 }, files: { x: 46 }, terminal: { x: 72 }, firstTask: { x: 310 }, logout: { x: -14 },
} satisfies Record<string, PanelItem>;

type Frame = { width: number; height: number; data: Uint8ClampedArray };

async function frame(page: Page): Promise<Frame> {
  const png = await display(page).screenshot({ animations: "disabled" });
  const { width, height, base64 } = await page.evaluate(async (source) => {
    const bytes = Uint8Array.from(atob(source), c => c.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
    const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!;
    context.drawImage(bitmap, 0, 0);
    const { width, height, data } = context.getImageData(0, 0, bitmap.width, bitmap.height);
    bitmap.close();
    let binary = "";
    for (let i = 0; i < data.length; i += 0x8000) binary += String.fromCharCode(...data.subarray(i, i + 0x8000));
    return { width, height, base64: btoa(binary) };
  }, png.toString("base64"));
  return { width, height, data: new Uint8ClampedArray(Buffer.from(base64, "base64")) };
}

/** The share of a rectangle's pixels that `matches` accepts. */
function share(image: Frame, x: number, y: number, width: number, height: number,
  matches: (r: number, g: number, b: number) => boolean): number {
  let count = 0;
  for (let row = y; row < y + height; row++) for (let column = x; column < x + width; column++) {
    const at = (row * image.width + column) * 4;
    if (matches(image.data[at]!, image.data[at + 1]!, image.data[at + 2]!)) count++;
  }
  return count / (width * height);
}

/** The focused window's title bar. Under the window's outline Openbox draws a
 * medium gray line across the whole bar, and then a dark gradient, which the
 * title and the icon interrupt. The bar of another window is nearly white.
 * The outline itself can be hidden: at the edge of the display, the page's
 * focus ring covers it. */
function focusedTitleBar(image: Frame, minimum = 200): { x: number; y: number; width: number } | null {
  const gray = (x: number, y: number, low: number, high: number) => {
    const at = (y * image.width + x) * 4;
    const rgb = [image.data[at]!, image.data[at + 1]!, image.data[at + 2]!];
    return Math.min(...rgb) >= low && Math.max(...rgb) <= high && Math.max(...rgb) - Math.min(...rgb) < 5;
  };
  for (let y = 0; y < image.height - 60; y++) {
    let start = -1;
    for (let x = 0; x <= image.width; x++) {
      const line = x < image.width && gray(x, y, 100, 150);
      if (line && start < 0) start = x;
      if (!line && start >= 0) {
        const quarter = start + Math.floor((x - start) / 4);
        if (x - start > minimum && gray(quarter, y + 1, 50, 90) && gray(quarter, y + 4, 50, 90)) {
          return { x: start, y, width: x - start };
        }
        start = -1;
      }
    }
  }
  return null;
}

/** Releases the pointer the display captured, so that the next motion is an
 * absolute position again. Escape would do that too, but the page also
 * hands the key to the focused guest window. */
async function releasePointer(page: Page) {
  await page.evaluate(() => { if (document.pointerLockElement) document.exitPointerLock(); });
  await expect.poll(() => page.evaluate(() => document.pointerLockElement === null)).toBe(true);
}

/** A point on the display, as a point on the page. */
async function pagePoint(page: Page, x: number, y: number) {
  const box = (await display(page).boundingBox())!;
  const size = await display(page).evaluate((canvas: HTMLCanvasElement) => [canvas.width, canvas.height] as const);
  return [box.x + x * box.width / size[0], box.y + y * box.height / size[1]] as const;
}

async function pointAt(page: Page, x: number, y: number, steps = 1) {
  await page.mouse.move(...await pagePoint(page, x, y), { steps });
}

async function clickAt(page: Page, x: number, y: number) {
  await releasePointer(page);
  await pointAt(page, x, y);
  await page.mouse.down();
  await page.mouse.up();
}

async function panelPoint(page: Page, item: PanelItem) {
  const size = await display(page).evaluate((canvas: HTMLCanvasElement) => [canvas.width, canvas.height] as const);
  return [item.x < 0 ? size[0] + item.x : item.x, size[1] - 14] as const;
}

async function clickPanel(page: Page, item: PanelItem) {
  await clickAt(page, ...await panelPoint(page, item));
}

async function showInternals(page: Page, tab: "Procs" | "VFS") {
  await releasePointer(page);
  await setInternalsOpen(page, true);
  await page.getByRole("tab", { name: tab, exact: true }).click();
}

async function showDisplay(page: Page) {
  await setInternalsOpen(page, false);
  const graphics = page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true });
  if (await graphics.isEnabled() && await graphics.getAttribute("aria-current") !== "true") await graphics.click();
  await expect(display(page)).toBeVisible();
}

/** Waits until exactly `count` processes run `program`. */
async function expectProcesses(page: Page, program: string, count: number) {
  await showInternals(page, "Procs");
  await expect(page.locator(".ktable tbody tr > td:last-child")
    .filter({ hasText: new RegExp(`^(?:/\\S*/)?${program}(?:\\s|$)`) }))
    .toHaveCount(count, { timeout: 90_000 });
  await showDisplay(page);
}

/** The text of /tmp/`name`, once it matches. The inspector reads it through
 * the kernel; its preview shows the file as it was when the row was opened. */
async function readTmp(page: Page, name: string, expected: RegExp): Promise<string> {
  await showInternals(page, "VFS");
  await page.getByRole("button", { name: "/", exact: true }).click();
  const row = (entry: string) => page.locator(".ktable tbody tr")
    .filter({ has: page.locator("td:first-child").getByText(entry, { exact: true }) }).first();
  await row("tmp/").click();
  const preview = page.locator("pre").filter({ hasText: expected });
  try {
    await expect.poll(async () => {
      await page.getByRole("button", { name: "refresh", exact: true }).click();
      if (await row(name).count() !== 1) return false;
      await row(name).click();
      return preview.isVisible();
    }, { timeout: 60_000, intervals: [500, 1_000] }).toBe(true);
  } catch (error) {
    await attachProcs(page, `${name}-procs.txt`);
    throw error;
  }
  const text = await preview.innerText();
  await showDisplay(page);
  return text;
}

/** Starts a program from the menu's Run dialog. */
async function run(page: Page, command: string) {
  await clickPanel(page, PANEL.menu);
  // Keys typed before the menu is open go to the focused window.
  await expect.poll(async () => {
    const image = await frame(page);
    return share(image, 90, image.height - 200, 50, 160, (r, g, b) => Math.min(r, g, b) > 240);
  }, { timeout: 30_000, message: "the menu is open" }).toBeGreaterThan(0.6);
  // Up from no selection is the last entry, Logout; Run is the one above.
  await page.keyboard.press("ArrowUp", { delay: 20 });
  await page.keyboard.press("ArrowUp", { delay: 20 });
  await page.keyboard.press("Enter", { delay: 20 });
  await expect.poll(async () => focusedTitleBar(await frame(page))?.width ?? 1_000,
    { timeout: 60_000, message: "the Run dialog has the focus" }).toBeLessThan(600);
  await page.waitForTimeout(500);
  await typePhysicalText(page, `${command}\n`, { delay: 20 });
  await expectProcesses(page, command, 1);
}

async function attachDisplay(page: Page, name: string) {
  const path = test.info().outputPath(name);
  await display(page).screenshot({ path });
  await test.info().attach(name, { path, contentType: "image/png" });
}

test("a person can work in the LXDE desktop", async ({ page }) => {
  test.setTimeout(600_000);

  await test.step("the session starts", async () => {
    await gotoMachine(page, "lxde");
    await waitForMachineBootInput(page);
    await expect(display(page)).toBeVisible({ timeout: 180_000 });
    // The panel is a gray gradient, the wallpaper is blue.
    await expect.poll(async () => {
      const image = await frame(page);
      return share(image, 400, image.height - 24, 600, 20, (r, g, b) => Math.max(r, g, b) - Math.min(r, g, b) < 8) > 0.95
        && share(image, 0, 0, 400, 400, (r, _g, b) => b > 120 && r < 90) > 0.8;
    }, { timeout: 180_000, message: "the panel and the wallpaper are painted" }).toBe(true);
    // The panel finds its launchers' programs after it is painted, and
    // ignores a click on a launcher until then. The icon comes with them.
    await expect.poll(async () => {
      const image = await frame(page);
      return share(image, PANEL.terminal.x - 8, image.height - 22, 16, 16, (r, g, b) => Math.min(r, g, b) > 150);
    }, { timeout: 60_000, message: "the panel shows its launchers" }).toBeGreaterThan(0.1);
    for (const program of ["lxsession", "openbox", "lxpanel", "pcmanfm"]) await expectProcesses(page, program, 1);
    await attachDisplay(page, "session.png");
  });

  let title: { x: number; y: number; width: number };
  await test.step("a panel launcher opens a focused terminal", async () => {
    await clickPanel(page, PANEL.terminal);
    await expect.poll(async () => (title = focusedTitleBar(await frame(page))!) !== null,
      { timeout: 90_000, message: "LXTerminal's window has the focus" }).toBe(true);
    await expectProcesses(page, "lxterminal", 1);
    await clickAt(page, title.x + title.width / 2, title.y + 120);
    await typePhysicalText(page, "tty > /tmp/lxde-tty\n", { delay: 20 });
    expect(await readTmp(page, "lxde-tty", /\/dev\/pts\/\d+/)).toContain("/dev/pts/");
  });

  await test.step("Ctrl+C interrupts a program in the terminal", async () => {
    await clickAt(page, title.x + title.width / 2, title.y + 120);
    await typePhysicalText(page, "sleep 1000\n", { delay: 20 });
    await expectProcesses(page, "sleep", 1);
    await clickAt(page, title.x + title.width / 2, title.y + 120);
    await page.keyboard.press("Control+c", { delay: 20 });
    await typePhysicalText(page, "echo rc=$? > /tmp/lxde-rc\n", { delay: 20 });
    expect((await readTmp(page, "lxde-rc", /rc=/)).trim()).toBe("rc=130");
  });

  await test.step("dragging the title bar moves the window", async () => {
    const before = focusedTitleBar(await frame(page))!;
    const grab = [before.x + 60, before.y + 9] as const;
    await releasePointer(page);
    await pointAt(page, ...grab);
    await page.mouse.down();
    // At the speed of a hand: Openbox starts the move at the first motion.
    for (let step = 1; step <= 10; step++) {
      await pointAt(page, grab[0] + 15 * step, grab[1] + 9 * step);
      await page.waitForTimeout(30);
    }
    await page.mouse.up();
    await expect.poll(async () => {
      const after = focusedTitleBar(await frame(page));
      return after !== null && Math.abs(after.x - before.x - 150) <= 4 && Math.abs(after.y - before.y - 90) <= 4;
    }, { timeout: 30_000 }).toBe(true);
    title = focusedTitleBar(await frame(page))!;
    await attachDisplay(page, "moved.png");
  });

  await test.step("pointing at a task button leaves the panel running", async () => {
    // A crash would go unnoticed, because lxsession starts the panel again.
    await showInternals(page, "Procs");
    const panel = page.locator(".ktable tbody tr").filter({ has: page.locator("td:last-child", { hasText: /lxpanel/ }) });
    const row = await panel.innerText();
    await showDisplay(page);
    await releasePointer(page);
    await pointAt(page, ...await panelPoint(page, PANEL.firstTask), 5);
    await page.waitForTimeout(1_000);
    await showInternals(page, "Procs");
    expect((await panel.innerText()).trim().split(/\s+/)[0]).toBe(row.trim().split(/\s+/)[0]);
    await showDisplay(page);
  });

  let editor: { x: number; y: number; width: number } | null = null;
  await test.step("the menu's Run dialog starts the editor, which saves a file", async () => {
    await run(page, "l3afpad");
    // The new window takes the focus from the terminal. Their heights on the
    // display tell them apart; the pointer can cover part of a bar's width.
    await expect.poll(async () => {
      editor = focusedTitleBar(await frame(page));
      return editor !== null && Math.abs(editor.y - title.y) > 4;
    }, { timeout: 90_000, message: "the editor's window has the focus" }).toBe(true);
    await clickAt(page, editor!.x + editor!.width / 2, editor!.y + 150);
    await typePhysicalText(page, "Hello from LXDE (100%)", { delay: 20 });
    await page.keyboard.press("Control+s", { delay: 20 });
    await page.waitForTimeout(2_000);
    await typePhysicalText(page, "/tmp/lxde-note.txt", { delay: 20 });
    await attachDisplay(page, "editor.png");
    // GTK looks the folder up in the background and ignores Enter until then.
    await page.waitForTimeout(1_000);
    await page.keyboard.press("Enter", { delay: 20 });
    expect((await readTmp(page, "lxde-note.txt", /Hello/)).trim()).toBe("Hello from LXDE (100%)");
  });

  await test.step("the file manager opens a window", async () => {
    await clickPanel(page, PANEL.files);
    await expect.poll(async () => {
      const image = await frame(page);
      const bar = focusedTitleBar(image);
      // The editor is as white as a folder, but not at the same height.
      return bar !== null && Math.abs(bar.y - editor!.y) > 4 && share(image, bar.x + bar.width - 200, bar.y + 200, 150, 100,
        (r, g, b) => Math.min(r, g, b) > 240) > 0.9;
    }, { timeout: 60_000 }).toBe(true);
    await attachDisplay(page, "files.png");
  });

  await test.step("the file manager opens a picture in the image viewer", async () => {
    // This takes the MIME database, which tells what the file is, and the
    // list of programs for each type.
    const bar = focusedTitleBar(await frame(page))!;
    await page.keyboard.press("Control+l", { delay: 20 });
    await typePhysicalText(page, "/usr/share/lxde/wallpapers\n", { delay: 20 });
    const icon = [bar.x + 203, bar.y + 123] as const;
    // The icon of a picture has colors; the one for an unknown type is gray.
    await expect.poll(async () => share(await frame(page), icon[0] - 24, icon[1] - 24, 48, 48,
      (r, g, b) => Math.max(r, g, b) - Math.min(r, g, b) > 40),
      { timeout: 30_000, message: "the folder shows pictures" }).toBeGreaterThan(0.1);
    // Each thumbnail that arrives makes the view lay its file out again, and
    // until then a click finds nothing there. Wait for a still picture.
    let last = "";
    await expect.poll(async () => {
      const image = await frame(page);
      const folder: number[] = [];
      for (let y = bar.y + 90; y < bar.y + 200; y++) {
        for (let x = bar.x + 155; x < bar.x + 445; x++) folder.push(image.data[(y * image.width + x) * 4]!);
      }
      const before = last;
      last = folder.join();
      return last === before;
    }, { timeout: 30_000, intervals: [500], message: "the folder is still" }).toBe(true);
    await releasePointer(page);
    await pointAt(page, ...icon);
    // At a hand's pace: libinput takes a press within 25 ms of the last
    // change for a bouncing switch and drops it.
    for (let click = 0; click < 2; click++) {
      await page.waitForTimeout(60);
      await page.mouse.down({ clickCount: click + 1 });
      await page.waitForTimeout(60);
      await page.mouse.up({ clickCount: click + 1 });
    }
    await expectProcesses(page, "gpicview", 1);
    await expect.poll(async () => {
      const image = await frame(page);
      const viewer = focusedTitleBar(image);
      return viewer !== null && viewer.width > 900
        && share(image, viewer.x + 20, viewer.y + 100, 300, 300, (r, _g, b) => b > 120 && r < 90) > 0.8;
    }, { timeout: 60_000, message: "the viewer shows the picture" }).toBe(true);
    await attachDisplay(page, "picture.png");
  });

  await test.step("a puzzle starts and can be played", async () => {
    // The task bar's first windows are the terminal and the editor.
    await run(page, "sgt-mines");
    let board: { x: number; y: number; width: number } | null = null;
    // Mines' gray board has numbers only after the first square is opened.
    const colored = (image: Frame) => share(image, board!.x, board!.y + 50, board!.width, 250,
      (r, g, b) => (b > 200 && r < 90 && g < 90) || (g > 100 && r < 60 && b < 60));
    await expect.poll(async () => {
      board = focusedTitleBar(await frame(page));
      return board !== null && board.width < 300;
    }, { timeout: 90_000, message: "the puzzle's window has the focus" }).toBe(true);
    await page.waitForTimeout(1_000);
    expect(colored(await frame(page))).toBe(0);
    await clickAt(page, board!.x + board!.width / 2, board!.y + 160);
    await expect.poll(async () => colored(await frame(page)), { timeout: 30_000 }).toBeGreaterThan(0);
    await attachDisplay(page, "mines.png");
  });

  await test.step("logging out ends the session", async () => {
    await clickPanel(page, PANEL.logout);
    await expectProcesses(page, "lxsession-logout", 1);
    await page.waitForTimeout(3_000);
    await attachDisplay(page, "logout.png");
    // The dialog is in the middle of the display; Logout is its second button.
    const size = await display(page).evaluate((canvas: HTMLCanvasElement) => [canvas.width, canvas.height] as const);
    await clickAt(page, size[0] / 2, size[1] / 2 + 73);
    await releasePointer(page);
    await expectMachineProgramExit(page, "startx", 0, 60_000);
  });
});
