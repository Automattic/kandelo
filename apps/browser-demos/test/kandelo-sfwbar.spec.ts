import { expectComputerProgramExit, showsAfterExitPrompt } from "./support/computer-program-exit";
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoComputer, waitForComputerBootInput } from "./support/kandelo-computer";
import { setInternalsOpen } from "./support/dock";
import { footFrame, type Rect } from "./support/labwc-frame";
import { typePhysicalText } from "./support/physical-typing";
import { runTerminalCommand } from "./support/terminal-command";
import { attachProcs } from "./support/procs-evidence";

// Every normal runner project exercises its real renderer without taking
// desktop focus. Worker-scoped headless belongs at file scope.
test.use({ headless: true, deviceScaleFactor: 1, viewport: { width: 1440, height: 1000 } });

const scene = (page: Page) => page.locator(".kcomputer-view-primary-slot:not(.is-hidden) .kmodeset-canvas").first();
const owner = async (page: Page) => Number(await page.locator(".kcomputer-view-primary .kmodeset-surface")
  .getAttribute("data-kms-owner-pid"));

/** Release browser pointer capture before using controls outside the guest.
 * Do not press Escape for this. The app's Escape handler releases capture,
 * but the same key also reaches the focused guest window, as Escape over
 * the display always does. There it lands in the shell, often while the
 * previous command still runs, and bash's readline joins it with the next
 * typed character as a Meta chord: Escape+s dropped the first "s" of
 * "sfw_snap", and Escape+P opened a history search that swallowed the
 * whole "PS1=..." command. Release through the document instead, as the
 * Freeciv absolute-input checks do, so the guest receives no key.
 */
async function releasePointer(page: Page) {
  await page.evaluate(() => {
    // Keep the real native request. Release asynchronous capture completions
    // too, as the Freeciv absolute-input fixtures do: checking only the
    // current element can miss a click's still-pending request.
    const scope = globalThis as typeof globalThis & { __sfwbarReleaseCapture?: () => void };
    if (!scope.__sfwbarReleaseCapture) {
      scope.__sfwbarReleaseCapture = () => {
        if (document.pointerLockElement) document.exitPointerLock();
      };
      document.addEventListener("pointerlockchange", scope.__sfwbarReleaseCapture);
    }
    scope.__sfwbarReleaseCapture();
  });
  await expect.poll(() => page.evaluate(() => document.pointerLockElement === null)).toBe(true);
}

async function surface(page: Page, label: "Graphics" | "Internals") {
  if (label === "Internals") await waitForComputerBootInput(page);
  await releasePointer(page);
  await expect(page.getByRole("button", { name: "More", exact: true }))
    .toBeEnabled({ timeout: 180_000 });
  await setInternalsOpen(page, label === "Internals");
  if (label === "Graphics") {
    const demo = page.getByLabel("Computer views").getByRole("button", { name: "Graphics", exact: true });
    if ((await demo.getAttribute("aria-current")) !== "true") await demo.click();
    await expect(scene(page)).toBeVisible();
  }
}

async function processes(page: Page, footCount: number) {
  await surface(page, "Internals");
  await page.getByRole("tab", { name: "Procs", exact: true }).click();
  const commands = page.locator(".ktable tbody tr > td:last-child");
  await expect(commands.filter({ hasText: /^(?:\/\S*\/)?foot(?:\s|$)/ }))
    .toHaveCount(footCount, { timeout: 90_000 });
  await expect(commands.filter({ hasText: /^(?:\/\S*\/)?sfwbar(?:\s|$)/ }))
    .toHaveCount(1, { timeout: 90_000 });
  await surface(page, "Graphics");
}

/** Read actual guest command results through the shipped VFS inspector.
 * This uses its kernel-owned readFile path, not a main-realm filesystem.
 */
async function readTmp(page: Page, name: string, expected: string | RegExp = "DATA_DIRS=", timeout = 60_000) {
  await surface(page, "Internals");
  await page.getByRole("tab", { name: "VFS", exact: true }).click();
  await page.getByRole("button", { name: "/", exact: true }).click();
  const row = (name: string) => page.locator(".ktable tbody tr").filter({
    has: page.locator("td:first-child", { hasText: new RegExp(`^${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}$`) }),
  }).first();
  await row("tmp/").click();
  // A row exists once the guest shell opens the file, and the preview shows
  // the bytes read when the row was opened. Reopen it from a refreshed
  // listing until the expected content is there.
  const preview = page.locator("pre").filter({ hasText: expected });
  await expect.poll(async () => {
    await page.getByRole("button", { name: "refresh", exact: true }).click();
    if (await row(name).count() !== 1) return false;
    await row(name).click();
    return preview.isVisible();
  }, { timeout, intervals: [500, 1_000] }).toBe(true);
  return preview.innerText();
}

type PaintedRect = Rect & { pixels: number; textRows: number };
type PagerCell = PaintedRect & { ink: string[] };
type Paint = {
  width: number; height: number; start: PaintedRect | null;
  pager: PagerCell | null;
  returnPager: { sameInk: boolean; gray: boolean; focusedNext: boolean } | null;
  menus: PaintedRect[]; highlights: PaintedRect[]; tasks: Rect[];
  red: number; blue: number; green: number; purple: number;
};

/** Inspect screenshots of the real KMS renderer. The palette is the shipped
 * sfwbar.config: #40516b Start/hover, #323232 panel/menu, #eeeeee label text.
 * Connected filled rectangles and separate glyph rows exclude a cursor or
 * terminal output from satisfying panel/menu readiness.
 */
async function paint(page: Page, savedPager?: PagerCell, menuEdge?: number): Promise<Paint> {
  const png = await scene(page).screenshot({ animations: "disabled" });
  return page.evaluate(async ([base64, savedPager, menuEdge]: readonly [string, PagerCell | undefined, number | undefined]) => {
    const bytes = Uint8Array.from(atob(base64), c => c.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
    const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!;
    context.drawImage(bitmap, 0, 0);
    const { width, height, data } = context.getImageData(0, 0, bitmap.width, bitmap.height);
    bitmap.close();
    const blue = new Uint8Array(width * height), gray = new Uint8Array(width * height);
    const ink = new Uint8Array(width * height);
    let red = 0, terminalBlue = 0, green = 0, purple = 0;
    for (let i = 0; i < blue.length; i++) {
      const r = data[i * 4], g = data[i * 4 + 1], b = data[i * 4 + 2];
      blue[i] = Math.abs(r - 64) <= 2 && Math.abs(g - 81) <= 2 && Math.abs(b - 107) <= 2 ? 1 : 0;
      gray[i] = Math.abs(r - 50) <= 1 && Math.abs(g - 50) <= 1 && Math.abs(b - 50) <= 1 ? 1 : 0;
      ink[i] = r > 180 && g > 180 && b > 180 ? 1 : 0;
      if (r > 210 && g < 45 && b < 45) red++;
      if (r < 45 && g < 70 && b > 210) terminalBlue++;
      if (r >= 20 && r <= 45 && g >= 170 && g <= 195 && b >= 50 && b <= 75) green++;
      if (r >= 170 && r <= 195 && g >= 20 && g <= 45 && b >= 170 && b <= 195) purple++;
    }
    function runs(values: boolean[], gap: number) {
      const result: [number, number][] = [];
      let start = -1, last = -1;
      for (let i = 0; i <= values.length + gap; i++) {
        if (values[i]) { if (start < 0) start = i; last = i; }
        else if (start >= 0 && i - last > gap) { result.push([start, last]); start = -1; }
      }
      return result;
    }
    function components(original: Uint8Array, minWidth = 35, rowInk = 8): PaintedRect[] {
      const mask = original.slice(), queue = new Int32Array(mask.length), result: PaintedRect[] = [];
      for (let seed = 0; seed < mask.length; seed++) {
        if (!mask[seed]) continue;
        let head = 0, tail = 1, left = width, top = height, right = 0, bottom = 0;
        queue[0] = seed; mask[seed] = 0;
        while (head < tail) {
          const p = queue[head++], x = p % width, y = Math.floor(p / width);
          left = Math.min(left, x); right = Math.max(right, x);
          top = Math.min(top, y); bottom = Math.max(bottom, y);
          const visit = (n: number) => { if (mask[n]) { mask[n] = 0; queue[tail++] = n; } };
          if (x) visit(p - 1); if (x + 1 < width) visit(p + 1);
          if (y) visit(p - width); if (y + 1 < height) visit(p + width);
        }
        const w = right - left + 1, h = bottom - top + 1;
        if (w < minWidth || h < 14 || tail < w * h * 0.6) continue;
        const rows: boolean[] = [];
        for (let y = top; y <= bottom; y++) {
          let count = 0;
          for (let x = left; x <= right; x++) count += ink[y * width + x];
          rows.push(count >= rowInk);
        }
        result.push({ x: left, y: top, width: w, height: h, pixels: tail,
          textRows: runs(rows, 3).filter(([a, b]) => b - a >= 5).length });
      }
      return result;
    }
    const colored = components(blue);
    const start = colored.find(r => r.x < 80 && r.y > height - 90 && r.width >= 45
      && r.width < 150 && r.height >= 25 && r.height < 75 && r.textRows === 1) ?? null;
    // The default pager is the first button after Start. Its focused cell
    // uses the shipped blue palette, including a narrow Sway numeral. This
    // separate classifier leaves every menu/task ink threshold unchanged.
    // A filled white button cannot supply the required blue background.
    const pagerRect = start ? components(blue, 16, 1).find(r =>
      r.x >= start.x + start.width && r.x <= start.x + start.width + 8
      && Math.abs(r.y - start.y) <= 8 && r.height >= start.height - 12
      && r.height <= start.height + 4 && r.width < 200 && r.textRows === 1) : undefined;
    const cellInk = (rect: Rect) => Array.from({ length: rect.height }, (_, y) => {
        let row = "";
        // Rounded button-border pixels change with focus independently of
        // the label. Preserve the full cell for geometry/background checks,
        // but compare only its true interior with the unchanged ink threshold.
        for (let x = 0; x < rect.width; x++) row += x > 0 && y > 0
          && x < rect.width - 1 && y < rect.height - 1 ? ink[(rect.y + y) * width + rect.x + x] : 0;
        return row;
      });
    const pager: PagerCell | null = pagerRect ? { ...pagerRect, ink: cellInk(pagerRect) } : null;
    let returnPager: Paint["returnPager"] = null;
    if (savedPager) {
      if (savedPager.x + savedPager.width > width || savedPager.y + savedPager.height > height)
        throw new Error("saved pager left the rendered output");
      const current = cellInk(savedPager);
      const near = (mask: string[], x: number, y: number) => {
        for (let dy = -1; dy <= 1; dy++) for (let dx = -1; dx <= 1; dx++)
          if (mask[y + dy]?.[x + dx] === "1") return true;
        return false;
      };
      // Changing the focused background can alter antialiased edge pixels.
      // Require both actual glyph masks within one pixel, not just any ink
      // in the remembered rectangle (nor a white-filled button).
      const included = (a: string[], b: string[]) => a.every((row, y) =>
        Array.from(row).every((pixel, x) => pixel !== "1" || near(b, x, y)));
      let grayPixels = 0;
      for (let y = 0; y < savedPager.height; y++) for (let x = 0; x < savedPager.width; x++)
        grayPixels += gray[(savedPager.y + y) * width + savedPager.x + x];
      returnPager = {
        sameInk: current.some(row => row.includes("1")) && included(savedPager.ink, current) && included(current, savedPager.ink),
        gray: grayPixels >= savedPager.width * savedPager.height * 0.6,
        focusedNext: components(blue, 16, 1).some(r =>
          r.x >= savedPager.x + savedPager.width && r.x <= savedPager.x + savedPager.width + 8
          && Math.abs(r.y - savedPager.y) <= 2 && Math.abs(r.height - savedPager.height) <= 2
          && Math.abs(r.width - savedPager.width) <= 4 && r.textRows === 1),
      };
    }
    // The panel's own #323232 background starts a few rows above the Start
    // fill (Labwc: 3), and a popup can end right on it; stop well above
    // Start so the panel row never joins a menu into one wide component.
    const menuMask = new Uint8Array(width * height);
    if (start) for (let p = 0; p < menuMask.length; p++)
      if (Math.floor(p / width) < start.y - 8) menuMask[p] = gray[p] || blue[p];
    // GTK places a submenu against its parent item's edge; whether a gap is
    // left depends on the compositor's popup placement (Labwc abuts it), and
    // the open item's highlight and the submenu's fills would then form one
    // component. A caller that knows the parent menu's right edge measures
    // only what lies right of it, so a flush submenu is its own rectangle.
    if (menuEdge !== undefined)
      for (let y = 0; y < height; y++)
        for (let x = 0; x < Math.min(menuEdge, width); x++) menuMask[y * width + x] = 0;
    // A text row needs only 5 bright pixels across the menu: short
    // antialiased labels such as the window-operations menu's "focus"
    // reach 8 in just their first and last rows, which then count as no
    // row at all (that menu measured 3 rows for its 4 entries).
    const menus = components(menuMask, 35, 5).filter(r => r.width >= 80 && r.width < 450
      && r.height >= 24 && r.height < 350 && r.textRows > 0);
    const highlights = colored.filter(r => start && r.y + r.height < start.y
      && r.width >= 80 && r.width < 450 && r.height < 65 && r.textRows === 1);
    const tasks: Rect[] = [];
    if (start && pager) {
      const cols: boolean[] = [];
      const begin = pager.x + pager.width + 2, end = width - 120;
      for (let x = begin; x < end; x++) {
        let n = 0;
        for (let y = start.y + 4; y < start.y + start.height - 4; y++) n += ink[y * width + x];
        cols.push(n >= 2 && n < start.height * 0.8);
      }
      for (const [a, b] of runs(cols, 8)) if (b - a >= 20)
        tasks.push({ x: begin + a, y: start.y, width: b - a + 1, height: start.height });
    }
    return { width, height, start, pager, returnPager, menus, highlights, tasks, red, blue: terminalBlue, green, purple };
  }, [png.toString("base64"), savedPager, menuEdge] as const);
}

/** Hover a bar widget as a person does before clicking it, and wait for
 * GTK to show the widget's tooltip (sfwbar.config gives Start the tooltip
 * "Applications" and enables task tooltips). Upstream SFWBar requests
 * on-demand keyboard interactivity only while the pointer is over its bar
 * (bar.c enter/leave), and Sway and Labwc give an on-demand layer the
 * keyboard on a click only once that request is committed. A tooltip
 * appears only after SFWBar has processed the pointer's entry and rested
 * motion, so it is a painted sign that the following click can focus the
 * bar. Without the hover, keys meant for a bar menu reach the focused
 * window instead. The tooltip is a popup just above the panel; the
 * cursor stays on the widget inside the panel row. Its dark background
 * can match a dark desktop. Look for the painted label above the hovered
 * widget, outside the pointer's row. Task titles can paint narrower labels
 * than the Start tooltip.
 */
async function hoverBar(page: Page, frame: Paint, rect: Rect) {
  await releasePointer(page);
  const before = (await scene(page).screenshot({ animations: "disabled" })).toString("base64");
  const box = (await scene(page).boundingBox())!;
  await page.mouse.move(box.x + (rect.x + rect.width / 2) * box.width / frame.width,
    box.y + (rect.y + rect.height / 2) * box.height / frame.height);
  const panelTop = frame.start!.y;
  await expect.poll(async () => {
    const after = (await scene(page).screenshot({ animations: "disabled" })).toString("base64");
    return page.evaluate(async ([before, after, panelTop, widget]) => {
      const decode = async (base64: string) => {
        const bytes = Uint8Array.from(atob(base64), c => c.charCodeAt(0));
        const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
        const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!;
        context.drawImage(bitmap, 0, 0);
        const image = context.getImageData(0, 0, bitmap.width, bitmap.height);
        bitmap.close();
        return image;
      };
      const a = await decode(before), b = await decode(after);
      if (a.width !== b.width || a.height !== b.height) return false;
      const { width } = a;
      const left = Math.max(0, widget.x - widget.width);
      const right = Math.min(width, widget.x + 2 * widget.width);
      let count = 0, top = panelTop, bottom = -1;
      for (let y = Math.max(0, panelTop - 150); y < Math.min(panelTop, a.height); y++) {
        for (let x = left; x < right; x++) {
          const at = (y * width + x) * 4;
          if (Math.max(...[0, 1, 2].map(c => Math.abs(a.data[at + c] - b.data[at + c]))) <= 35) continue;
          count++;
          top = Math.min(top, y); bottom = Math.max(bottom, y);
        }
      }
      return count >= 40 && bottom - top >= 8;
    }, [before, after, panelTop, rect] as const);
  }, { timeout: 30_000, intervals: [250, 500, 1_000] }).toBe(true);
}

async function clickRect(page: Page, frame: Paint, rect: Rect, button: "left" | "right" = "left", holdMs = 0) {
  const box = (await scene(page).boundingBox())!;
  // Screenshot rectangles are absolute coordinates. A locked pointer uses
  // relative motion from the browser's captured position, which need not
  // match the last automation coordinate. Release capture before targeting
  // an absolute rectangle; the following real click may capture it again.
  await releasePointer(page);
  await page.mouse.move(box.x + (rect.x + rect.width / 2) * box.width / frame.width,
    box.y + (rect.y + rect.height / 2) * box.height / frame.height);
  await page.mouse.down({ button });
  if (holdMs) await page.waitForTimeout(holdMs);
  await page.mouse.up({ button });
}

/** Foot paints a filled cursor only while it owns keyboard focus. Read
 * solid horizontal runs rather than connected components: a cursor in the
 * first column touches the window border, which belongs to a larger shape.
 * These commands leave the cursor on a blank, non-blinking prompt cell. */
async function hasFocusedFootCursor(page: Page, panelTop: number, rect?: Rect): Promise<boolean> {
  const png = await scene(page).screenshot({ animations: "disabled" });
  return page.evaluate(async ([base64, panelTop, rect]) => {
    const bytes = Uint8Array.from(atob(base64), c => c.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
    const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!;
    context.drawImage(bitmap, 0, 0);
    const { width, height, data } = context.getImageData(0, 0, bitmap.width, bitmap.height);
    bitmap.close();
    const heights = new Uint16Array(width);
    const left = Math.max(0, rect?.x ?? 0);
    const right = Math.min(width, rect ? rect.x + rect.width : width);
    const top = Math.max(0, rect?.y ?? 0);
    const bottom = Math.min(height, panelTop, rect ? rect.y + rect.height : height);
    for (let y = top; y < bottom; y++) {
      const row = new Uint8Array(width);
      let start = -1;
      for (let x = left; x <= right; x++) {
        const at = (y * width + x) * 4;
        const r = data[at], g = data[at + 1], b = data[at + 2];
        const white = x < right && Math.min(r, g, b) > 155
          && Math.max(r, g, b) - Math.min(r, g, b) < 35;
        if (white && start < 0) start = x;
        if (!white && start >= 0) {
          if (x - start >= 6 && x - start <= 24) row.fill(1, start, x);
          start = -1;
        }
      }
      for (let x = 0; x < width; x++) heights[x] = row[x] ? heights[x] + 1 : 0;
      let span = 0;
      for (const h of heights) {
        span = h >= 18 ? span + 1 : 0;
        if (span >= 8) return true;
      }
    }
    return false;
  }, [png.toString("base64"), panelTop, rect] as const);
}

/** Capture the same painted frame that acknowledges the native task update.
 * A terminal repaint can precede the panel's separate GTK repaint. */
async function paintWithTasks(page: Page, count: number): Promise<Paint> {
  let frame: Paint | undefined;
  await expect.poll(async () => {
    frame = await paint(page);
    return frame.tasks.length;
  }, { timeout: 60_000 }).toBe(count);
  return frame!;
}

async function hasFocusedTaskWidget(page: Page, rect: Rect) {
  const png = await scene(page).screenshot({ animations: "disabled" });
  return page.evaluate(async ([base64, rect]) => {
    const bytes = Uint8Array.from(atob(base64), c => c.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
    const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!;
    context.drawImage(bitmap, 0, 0);
    const { data } = context.getImageData(rect.x, rect.y, rect.width, rect.height);
    bitmap.close();
    let focused = 0;
    // sfwbar.config: button#taskbar_item.focused is #40516b.
    for (let at = 0; at < data.length; at += 4)
      if (Math.abs(data[at] - 64) <= 3 && Math.abs(data[at + 1] - 81) <= 3
        && Math.abs(data[at + 2] - 107) <= 3) focused++;
    return focused > rect.width * rect.height * 0.4;
  }, [png.toString("base64"), rect] as const);
}

async function focusedSwayClient(page: Page, panelTop: number) {
  const png = await scene(page).screenshot({ animations: "disabled" });
  return page.evaluate(async ([base64, panelTop]) => {
    const bytes = Uint8Array.from(atob(base64), c => c.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
    const ctx = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!;
    ctx.drawImage(bitmap, 0, 0);
    const { width, height, data } = ctx.getImageData(0, 0, bitmap.width, bitmap.height);
    bitmap.close();
    const blue = (x: number, y: number) => {
      const at = (y * width + x) * 4;
      return Math.abs(data[at] - 40) <= 2 && Math.abs(data[at + 1] - 85) <= 2
        && Math.abs(data[at + 2] - 119) <= 2;
    };
    for (let y = 0; y < Math.min(height, panelTop); y++) {
      let start = -1;
      for (let x = 0; x <= width; x++) {
        const focused = x < width && blue(x, y);
        if (focused && start < 0) start = x;
        if (!focused && start >= 0) {
          if (x - start > 100) {
            let bottom = y;
            while (bottom < panelTop && blue(x - 3, bottom)) bottom++;
            return { client: { x: start, y: bottom + 1, width: x - start,
                height: panelTop - bottom - 1 } };
          }
          start = -1;
        }
      }
    }
    return null;
  }, [png.toString("base64"), panelTop] as const);
}

/** Task activation precedes the on-demand layer's keyboard handoff. Leave
 * its hover area, then observe the selected client's own focused cursor. */
async function focusTask(page: Page, frame: Paint, rect: Rect, compositor: "sway" | "labwc") {
  await dismissCaptureAlert(page);
  const panelTop = frame.start!.y;
  // The panel can paint a selected task before Sway changes the focused
  // titlebar. If we click a different task, fence that change in both places.
  const switchingTask = frame.tasks.length > 1 && !(await hasFocusedTaskWidget(page, rect));
  const previous = compositor === "sway" && switchingTask ? await focusedSwayClient(page, panelTop) : null;
  if (switchingTask) await hoverBar(page, frame, rect);
  await clickRect(page, frame, rect);
  await releasePointer(page);
  const box = (await scene(page).boundingBox())!;
  await page.mouse.move(box.x + box.width * 0.6,
    box.y + (rect.y + rect.height / 2) * box.height / frame.height);
  await expect.poll(() => hasFocusedTaskWidget(page, rect),
    { timeout: 30_000, intervals: [250, 500, 1_000] }).toBe(true);
  await waitForFootKeyboardFocus(page, frame, compositor, previous?.client);
}

async function dismissCaptureAlert(page: Page) {
  // Moving the pointer to the alert over the canvas can change Sway's
  // focused window before the keyboard handoff. Activate it with the keyboard.
  const captureAlert = page.getByRole("button", { name: "Dismiss pointer lock error", exact: true });
  if (await captureAlert.isVisible()) await captureAlert.press("Enter");
}

async function waitForFootKeyboardFocus(page: Page, frame: Paint, compositor: "sway" | "labwc", previous?: Rect) {
  await dismissCaptureAlert(page);
  await scene(page).focus();
  const box = (await scene(page).boundingBox())!;
  let target: Rect | null = null;
  if (compositor === "sway") {
    await expect.poll(async () => {
      const title = await focusedSwayClient(page, frame.start!.y);
      if (title === null) return false;
      if (previous && previous.x === title.client.x && previous.y === title.client.y) return false;
      target = title.client;
      return true;
    }, { timeout: 30_000, message: "selected Sway client has a painted focused titlebar" }).toBe(true);
  } else {
    // Labwc raises the activated client. Its foreground Foot body is the
    // largest connected dark client, independent of the panel highlight.
    target = (await footFrame(page)).foot;
    expect(target, "activated Labwc client is painted").not.toBeNull();
  }
  // Enter the already-activated client's surface. A server-side titlebar
  // can retain Sway's layer keyboard focus; entry into the client completes
  // the on-demand panel handoff without another activation click.
  await page.mouse.move(box.x + (target!.x + target!.width / 2) * box.width / frame.width,
    box.y + (target!.y + target!.height / 2) * box.height / frame.height);
  // This is the newly selected client's cursor, not another window's old
  // cursor. Do not require observing a transient unfocused frame: native
  // focus can leave and return before a screenshot is taken.
  await expect.poll(() => hasFocusedFootCursor(page, frame.start!.y, target!),
    { timeout: 30_000 }).toBe(true);
}

async function screenshot(page: Page, name: string, frame: Paint) {
  await test.info().attach(name, { body: await scene(page).screenshot(), contentType: "image/png" });
  await test.info().attach(`${name}-geometry`, { body: JSON.stringify(frame), contentType: "application/json" });
}

type WorkspaceEvidence = {
  phase: string;
  workspaces: { id: number; num: number; name: string; focused: boolean; visible: boolean }[];
  windows: { workspace: string; id: number; pid: number; name: string; app_id: string; focused: boolean }[];
};

/** Query ordinary IPC from the actual first Foot. The switch command keeps
 * executing after its window becomes hidden; the return uses only the real
 * painted pager. No observer process or test-only workspace pins are needed.
 */
async function workspaceRoundTrip(page: Page, initial: Paint) {
  const pager = initial.pager!;
  // The native swaymsg client writes real IPC replies in the guest. Read the
  // completed files through VFS and project them on the test side; jq is not
  // a runtime dependency of the desktop or its panel.
  const snapshotFunction = "sfw_snap(){ "
    + "swaymsg -r -t get_workspaces > /tmp/sfwbar-$1-workspaces.raw && "
    + "swaymsg -r -t get_tree > /tmp/sfwbar-$1-tree.raw; }; ";
  const report = (phase: string) => "sfw_rc=$?; "
    + `printf 'SFWBAR_IPC:${phase}:%s\\n' \"$sfw_rc\" > /tmp/sfwbar-${phase}\n`;
  const readEvidence = async (phase: string) => {
    const completed = await readTmp(page, `sfwbar-${phase}`, `SFWBAR_IPC:${phase}:`);
    expect(completed.trim(), "every actual swaymsg command must succeed").toBe(`SFWBAR_IPC:${phase}:0`);
    const records: WorkspaceEvidence[] = [];
    for (const name of phase === "on2" ? ["before", "on2"] : [phase]) {
      const workspaces = JSON.parse(await readTmp(page, `sfwbar-${name}-workspaces.raw`, /^\s*\[/));
      const tree = JSON.parse(await readTmp(page, `sfwbar-${name}-tree.raw`, /^\s*\{/));
      expect(Array.isArray(workspaces)).toBe(true);
      const windows: WorkspaceEvidence["windows"] = [];
      const visit = (node: Record<string, unknown>, workspace?: string) => {
        if (node.type === "workspace") workspace = String(node.name);
        if (node.app_id === "foot") {
          expect(workspace).toBeDefined();
          windows.push({ workspace: workspace!, id: Number(node.id), pid: Number(node.pid),
            name: String(node.name), app_id: "foot", focused: node.focused === true });
        }
        for (const child of [...(node.nodes as Record<string, unknown>[] ?? []),
          ...(node.floating_nodes as Record<string, unknown>[] ?? [])]) visit(child, workspace);
      };
      visit(tree);
      records.push({ phase: name, workspaces, windows });
    }
    await test.info().attach(`sway-pager-${phase}-ipc`, { body: JSON.stringify(records), contentType: "application/json" });
    if (phase === "on2") {
      const reply = JSON.parse(await readTmp(page, "sfwbar-switch.raw", /^\s*\[/));
      expect(Array.isArray(reply) && reply.length > 0 && reply.every((row: { success: boolean }) => row.success === true),
        "the actual workspace-switch IPC response must acknowledge success").toBe(true);
    }
    return records;
  };
  const focusedWorkspace = (evidence: WorkspaceEvidence, name: string) => {
    expect(evidence.workspaces.filter(ws => ws.focused).map(ws => ws.name)).toEqual([name]);
    expect(evidence.workspaces.find(ws => ws.name === name)).toMatchObject({ num: Number(name), visible: true });
  };
  try {
    await typePhysicalText(page, snapshotFunction + "sfw_snap before && "
      + "swaymsg -r 'workspace 2' > /tmp/sfwbar-switch.raw && "
      + "sfw_snap on2; " + report("on2"), { delay: 20 });
    // The desktop as the line was typed, and the processes if its files
    // never appear (slice 7 Task 3c, the intermittent workspace file).
    await test.info().attach("sfwbar-on2-desktop.png", { body: await page.screenshot(), contentType: "image/png" });
    const [before, on2] = await readEvidence("on2").catch(async (error: unknown) => {
      await attachProcs(page, "sfwbar-on2-procs.txt");
      throw error;
    });
    expect(before.phase).toBe("before"); expect(on2.phase).toBe("on2");
    focusedWorkspace(before, "1"); focusedWorkspace(on2, "2");
    expect(before.windows).toHaveLength(1);
    const original = before.windows[0];
    expect(original).toMatchObject({ workspace: "1", app_id: "foot", name: "FIRST", focused: true });
    expect(original.id).toBeGreaterThan(0); expect(original.pid).toBeGreaterThan(0);
    expect(on2.windows).toEqual([{ ...original, focused: false }]);

    await surface(page, "Graphics");
    await expect.poll(async () => (await paint(page, pager)).returnPager,
      { timeout: 60_000, intervals: [500, 1_000] }).toEqual({ sameInk: true, gray: true, focusedNext: true });
    const on2Frame = await paint(page, pager);
    expect([on2Frame.width, on2Frame.height]).toEqual([initial.width, initial.height]);
    await screenshot(page, "sway-sfwbar-workspace-2-with-gray-1", on2Frame);
    await clickRect(page, on2Frame, pager);
    // Leaving the on-demand layer releases its keyboard focus. The browser
    // capture release can itself generate a pointer move at the pager's
    // original capture position, so finish that before returning the pointer
    // to the client. Workspace selection is still made only by the pager.
    await releasePointer(page);
    const clientBox = (await scene(page).boundingBox())!;
    await page.mouse.move(clientBox.x + clientBox.width * 0.5, clientBox.y + clientBox.height * 0.4);
    await expect.poll(async () => (await paint(page)).red, { timeout: 60_000 }).toBeGreaterThan(200);
    await expect.poll(async () => (await paint(page)).tasks.length, { timeout: 60_000 }).toBe(1);
    // A query typed into the returned original shell must execute there.
    // Merely seeing a pager repaint or another client cannot satisfy this.
    await scene(page).focus();
    await typePhysicalText(page, "sfw_snap returned; " + report("returned"), { delay: 20 });
    const [returned] = await readEvidence("returned");
    expect(returned.phase).toBe("returned"); focusedWorkspace(returned, "1");
    expect(returned.windows).toEqual([original]);
    // The now-empty workspace 2 may legitimately disappear after leaving it.
    await surface(page, "Graphics");
    await screenshot(page, "sway-sfwbar-workspace-1-returned", await paint(page));
    await scene(page).focus();
  } catch (error) {
    // Keep raw native IPC as failure evidence as well as the projected
    // records. These are actual VFS files, never guest-memory views.
    for (const name of ["before-workspaces", "before-tree", "on2-workspaces", "on2-tree", "returned-workspaces", "returned-tree", "switch"]) {
      try {
        const raw = await readTmp(page, `sfwbar-${name}.raw`, /^\s*[\[{]/, 8_000);
        await test.info().attach(`sway-pager-${name}-raw`, { body: raw, contentType: "application/json" });
      } catch { /* Preserve the original acceptance failure if no file exists. */ }
    }
    throw error;
  }
}

for (const compositor of ["sway", "labwc"] as const) {
  test(`${compositor}: SFWBar native Start launches Terminal, focuses and closes clients, and exits with its compositor`, async ({ page }) => {
    test.skip(compositor === "labwc", "Labwc desktop is explicitly retired from the supported gallery and default build; its package sources remain available");
    test.setTimeout(600_000);
    // Why: the GTK panel is an explicit preset; plain Sway owns its native bar.
    await gotoComputer(page, compositor === "sway" ? "sway-sfwbar" : compositor);
    await surface(page, "Graphics");
    // J12 (slice 7 Task 3): the renderer label is kgpu, the GPU worker's presenter, where it was webgl2-gl, the kernel worker's.
    await expect.poll(async () => (await page.locator(".kdemo-surface-controls").allInnerTexts()).join(" "),
      { timeout: 180_000 }).toMatch(/\bkgpu\b/i);
    await expect.poll(() => owner(page), { timeout: 180_000 }).toBeGreaterThan(0);
    const compositorOwner = await owner(page);
    await expect.poll(async () => (await paint(page)).start !== null,
      { timeout: 180_000, intervals: [1_000] }).toBe(true);
    await expect.poll(async () => (await footFrame(page)).foot !== null, { timeout: 180_000 }).toBe(true);

    const first = await footFrame(page), bounds = first.foot!;
    const box = (await scene(page).boundingBox())!;
    await scene(page).click({ position: { x: (bounds.x + 30) * box.width / first.width,
      y: (bounds.y + 30) * box.height / first.height } });
    await typePhysicalText(page, "PS1=; tty > /tmp/sfwbar-first-tty; printf '\\033]0;FIRST\\007\\033[48;2;220;30;30mFIRST_READY\\033[0m\\n'\n", { delay: 20 });
    await expect.poll(async () => (await paint(page)).red, { timeout: 60_000 }).toBeGreaterThan(200);

    await expect.poll(async () => (await paint(page)).pager !== null, { timeout: 60_000 }).toBe(true);
    const desktop = await paintWithTasks(page, 1);
    expect(desktop.tasks, "default pager label must not become a task title").toHaveLength(1);
    await screenshot(page, `${compositor}-sfwbar-default-pager-and-first-task`, desktop);
    if (compositor === "sway") await workspaceRoundTrip(page, desktop);
    expect(await owner(page)).toBe(compositorOwner);

    // Guard the actual default desktop search path and entry inventory before
    // selecting the last sorted category. No test-only XDG or menu overrides.
    await typePhysicalText(page, "{ printf 'DATA_HOME=%s\\nDATA_DIRS=%s\\n' \"${XDG_DATA_HOME-}\" \"${XDG_DATA_DIRS-}\"; "
      + "for d in \"${XDG_DATA_HOME:-$HOME/.local/share}/applications\" /usr/local/share/applications /usr/share/applications; "
      + "do for f in \"$d\"/*.desktop; do if test -f \"$f\"; then printf 'FILE:%s\\n' \"$f\"; cat \"$f\"; fi; done; done; "
      + "printf 'INVENTORY_END\\n'; } > /tmp/sfwbar-inventory\n", { delay: 15 });
    // The VFS row appears as soon as the shell opens the file. Wait for the
    // marker the command writes last, not the first line, so the read sees
    // the whole inventory.
    const inventory = await readTmp(page, "sfwbar-inventory", "INVENTORY_END");
    expect(inventory).toMatch(/^DATA_HOME=\nDATA_DIRS=\n/);
    expect([...inventory.matchAll(/^FILE:(.+)$/gm)].map(m => m[1]).sort()).toEqual([
      "/usr/share/applications/kandelo-terminal.desktop", "/usr/share/applications/scummvm.desktop",
    ]);
    expect(inventory).toContain("Name=Terminal\n");
    expect(inventory).toContain("Categories=System;TerminalEmulator;");
    expect(inventory).toContain("Categories=Game;");
    await processes(page, 1);

    const panel = await paint(page);
    expect(panel.start).not.toBeNull();
    await screenshot(page, `${compositor}-sfwbar-panel`, panel);
    // The Start menu is driven by keys below, so the bar must take the
    // keyboard on this click (see hoverBar).
    await hoverBar(page, panel, panel.start!);
    await clickRect(page, panel, panel.start!);
    // Keep the bar's keyboard interactivity while moving the guest cursor
    // off Start's glyphs; an overlaid cursor can hide the pixel anchor used
    // to distinguish native popup rectangles from terminal output.
    const panelBox = (await scene(page).boundingBox())!;
    await page.mouse.move(panelBox.x + 400 * panelBox.width / panel.width,
      panelBox.y + (panel.start!.y + panel.start!.height / 2) * panelBox.height / panel.height);
    await expect.poll(async () => (await paint(page)).menus.some(r => r.textRows === 2),
      { timeout: 60_000, intervals: [500, 1_000] }).toBe(true);
    const categories = (await paint(page)).menus.find(r => r.textRows === 2)!;
    await screenshot(page, `${compositor}-sfwbar-native-appmenu`, await paint(page));

    // Upstream appmenu's sorted category labels are Games and System Tools
    // for the guarded two entries. GTK End/Right selects
    // System Tools and opens its genuine one-entry Terminal submenu.
    await page.keyboard.press("End"); await page.keyboard.press("ArrowRight");
    const terminalMenu = (p: Paint) => p.menus.find(r => r.textRows === 1
      && r.x >= categories.x + categories.width - 10 && r.height < categories.height * 0.65);
    const categoriesEdge = categories.x + categories.width;
    try {
      await expect.poll(async () => terminalMenu(await paint(page, undefined, categoriesEdge)) !== undefined,
        { timeout: 30_000 }).toBe(true);
    } catch (error) {
      await test.info().attach(`${compositor}-sfwbar-submenu-geometry`, { contentType: "application/json",
        body: JSON.stringify({ categories, frame: await paint(page, undefined, categoriesEdge) }) });
      throw error;
    }
    const submenu = await paint(page, undefined, categoriesEdge);
    await screenshot(page, `${compositor}-sfwbar-terminal-entry`, submenu);
    // GTK 3.24.34 gtkmenushell.c suppresses an initial release inside its
    // 500 ms MENU_SHELL_TIMEOUT. Exercise a completed ordinary menu press,
    // rather than racing that native interaction policy after a fresh popup.
    // https://github.com/GNOME/gtk/blob/3.24.34/gtk/gtkmenushell.c#L703-L814
    await clickRect(page, submenu, terminalMenu(submenu)!, "left", 550);
    // The real GTK menu action execs the shipped terminal launcher. A Start
    // repaint or process spawn alone cannot satisfy the rendered shell proof.
    await expect.poll(async () => (await paint(page)).menus.length, { timeout: 30_000 }).toBe(0);
    // Wait for two actual mapped title labels before Escape or dock input:
    // otherwise Escape can reach the still-open application menu and cancel
    // the launch. The bar-only glyph classifier excludes Start and clock;
    // its 20px minimum accepts both FIRST and foot's initial "foot" title.
    // Only the separately measured native pager ROI is excluded.
    await expect.poll(async () => (await paint(page)).tasks.length, { timeout: 60_000 }).toBe(2);
    await processes(page, 2);
    // Inspecting processes moved browser focus to the dock. Restore DOM
    // focus, then use the task buttons below to identify each client.
    await scene(page).focus();
    await typePhysicalText(page, "PS1=; printf '\\033]0;SECOND\\007\\033[48;2;30;50;220mSECOND_READY\\033[0m\\n'\n", { delay: 20 });
    await expect.poll(async () => (await paint(page)).blue, { timeout: 90_000 }).toBeGreaterThan(200);
    await expect.poll(async () => (await paint(page)).tasks.length, { timeout: 60_000 }).toBe(2);

    // Click actual title glyph runs rather than assumed taskbar cell widths.
    // Record the focused shell's actual PTY. A focus repaint, key echo,
    // or writing twice to the same PTY cannot pass the final file assertions.
    let tasks = await paintWithTasks(page, 2);
    await focusTask(page, tasks, tasks.tasks[0], compositor);
    await typePhysicalText(page, "tty > /tmp/sfwbar-left; "
      + "printf '\\033[48;2;30;180;60mFOCUSED_LEFT\\033[0m\\n'\n", { delay: 20 });
    await expect.poll(async () => (await paint(page)).green, { timeout: 60_000 }).toBeGreaterThan(200);
    await releasePointer(page);
    tasks = await paintWithTasks(page, 2);
    expect(tasks.tasks).toHaveLength(2);
    await focusTask(page, tasks, tasks.tasks[1], compositor);
    await typePhysicalText(page, "tty > /tmp/sfwbar-right; "
      + "printf '\\033[48;2;180;30;180mFOCUSED_RIGHT\\033[0m\\n'\n", { delay: 20 });
    await expect.poll(async () => (await paint(page)).purple, { timeout: 60_000 }).toBeGreaterThan(200);
    await screenshot(page, `${compositor}-sfwbar-two-task-focus`, await paint(page));
    expect(await owner(page)).toBe(compositorOwner);

    // Right-click this real task. The shipped winops menu has Focus, Close,
    // Minimize and Maximize; select its second actual painted row and click.
    await releasePointer(page);
    tasks = await paintWithTasks(page, 2);
    // The window-operations menu is driven by keys too (see hoverBar).
    await hoverBar(page, tasks, tasks.tasks[1]);
    await clickRect(page, tasks, tasks.tasks[1], "right");
    await expect.poll(async () => (await paint(page)).menus.some(r => r.textRows === 4),
      { timeout: 30_000 }).toBe(true);
    await page.keyboard.press("Home"); await page.keyboard.press("ArrowDown");
    await expect.poll(async () => (await paint(page)).highlights.length, { timeout: 30_000 }).toBe(1);
    const close = await paint(page);
    await screenshot(page, `${compositor}-sfwbar-close-action`, close);
    await clickRect(page, close, close.highlights[0], "left", 550);
    await processes(page, 1);
    await expect.poll(async () => (await paint(page)).tasks.length, { timeout: 60_000 }).toBe(1);
    expect(await owner(page)).toBe(compositorOwner);

    // A menu can keep the on-demand layer's keyboard focus after Close.
    // Activate the actual remaining task, then observe Foot's focus cursor
    // before typing. The task highlight alone can precede keyboard delivery.
    const remaining = await paintWithTasks(page, 1);
    await scene(page).focus();
    await focusTask(page, remaining, remaining.tasks[0], compositor);
    await typePhysicalText(page, `${compositor === "sway" ? "swaymsg exit" : "labwc --exit"}\n`, { delay: 20 });
    await expect.poll(() => owner(page), { timeout: 90_000 }).toBe(0);
    await expect(page.getByLabel("Computer views").getByRole("button", { name: "Terminal", exact: true }))
      .toHaveAttribute("aria-current", "true", { timeout: 60_000 });
    await releasePointer(page);
    if (compositor === "sway") {
      // Ruling C1 (slice 7 Task 3): on the sway-sfwbar kgpu display computer
      // the terminal's login shell execs Sway, so the shell left afterwards
      // never waited for it and `$?` (COMPOSITOR_STATUS before) is not its
      // status; the boot log reports the kernel's.
      await expectComputerProgramExit(page, "/usr/bin/sway", 0);
      await setInternalsOpen(page, false);
      // Keys typed before the after-exit shell starts reach no process.
      await expect.poll(async () => showsAfterExitPrompt(
        await page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows").innerText()),
      { timeout: 60_000, message: "the after-exit shell is at its prompt" }).toBe(true);
    } else {
      await page.locator(".kshell-terminal-slot:not([hidden]) .xterm-screen").click();
      await typePhysicalText(page, "printf 'COMPOSITOR_STATUS:%s\\n' \"$?\"\n", { delay: 20 });
      await expect.poll(() => page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows").innerText(),
        { timeout: 30_000 }).toContain("COMPOSITOR_STATUS:0");
    }
    const focus = await runTerminalCommand(page, "cat /tmp/sfwbar-first-tty /tmp/sfwbar-left /tmp/sfwbar-right");
    const ttys = focus.output.match(/\/dev\/pts\/\d+/g) ?? [];
    expect(ttys, focus.output).toHaveLength(3);
    const original = ttys[0];
    const focused = ttys.slice(1);
    expect(focused).toContain(original);
    expect(new Set(focused).size, "taskbar Focus delivered input to two distinct Foot shells").toBe(2);
    await expect.poll(async () => (await runTerminalCommand(page, "ps -A -o pid,comm")).output,
      { timeout: 90_000, intervals: [500, 1_000] }).not.toMatch(/(?:^|\s)(?:\/\S*\/)?(?:sfwbar|foot|sway|swaybar|swaybg|labwc)(?:\s|$)/m);
    expect(await owner(page)).toBe(0);
  });
}
