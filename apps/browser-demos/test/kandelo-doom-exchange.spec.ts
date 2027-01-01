// "Bring your own WAD" for the fbDOOM computer through Kandelo exchange: the
// file reaches the computer's agent (kxchgd), whose doom rule stores it and
// signals DOOM's launch wrapper, which restarts DOOM with it.
//
// The gate that matters is the /dev/fb0 handoff. fb0 is single-owner (EBUSY on
// a second open), so a successful reload requires the running fbdoom to exit
// and release the binding before the replacement can start. We prove that by
// watching the bound pid change AND fbDOOM re-render: the wrapper starts a new
// fbdoom only after the old one exited, so a fresh pid painting DOOM is
// evidence the WAD landed and was loaded.
//
// DOOM first plays the image's shareware doom1.wad, which the kernel fetches
// when it is opened; this spec uploads a WAD from the same address. If that fetch is unavailable the whole demo can't run,
// so the suite skips rather than reporting a false failure.

import { expect, type Locator, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gotoComputerOrSkip } from "./support/kandelo-computer";

const DOOM_WAD_URL = "https://cdn.jsdelivr.net/gh/gaborbata/vanilla-mocha-doom@15825a07a48806bcfb242a42afd5ee7cb3c9a3a4/wads/doom1.wad";

let wadPath = "";
let wadDir = "";

test.beforeAll(async () => {
  wadDir = mkdtempSync(join(tmpdir(), "kandelo-doom-exchange-"));
  wadPath = join(wadDir, "doom1.wad");
  try {
    const res = await fetch(DOOM_WAD_URL);
    if (!res.ok) return;
    const buf = Buffer.from(await res.arrayBuffer());
    // A valid IWAD begins with the ASCII magic "IWAD".
    if (buf.length < 12 || buf.toString("ascii", 0, 4) !== "IWAD") return;
    writeFileSync(wadPath, buf);
  } catch {
    // Left unwritten → tests skip below.
  }
});

test.afterAll(() => {
  if (wadDir) rmSync(wadDir, { recursive: true, force: true });
});

async function bootDoomOrSkip(page: Page): Promise<Locator> {
  test.skip(!existsSync(wadPath), "doom1.wad unavailable (offline) — demo can't run");
  await gotoComputerOrSkip(page, "doom");
  const canvas = page.locator("canvas.kframebuffer-canvas").first();
  await expect(canvas).toBeVisible({ timeout: 180_000 });
  // Wait until fbDOOM has fetched its IWAD and painted the title screen.
  await expect.poll(() => distinctColors(canvas), {
    timeout: 120_000,
    intervals: [1_000, 2_000, 3_000],
  }).toBeGreaterThan(4);
  return canvas;
}

function distinctColors(canvas: Locator): Promise<number> {
  return canvas.evaluate((el: HTMLCanvasElement) => {
    const ctx = el.getContext("2d");
    if (!ctx) return 0;
    const { data } = ctx.getImageData(0, 0, el.width, el.height);
    const seen = new Set<number>();
    for (let i = 0; i < data.length; i += 4) {
      seen.add((data[i] << 16) | (data[i + 1] << 8) | data[i + 2]);
      if (seen.size > 8) break;
    }
    return seen.size;
  });
}

async function boundPid(page: Page): Promise<number | null> {
  const title = (
    await page
      .locator(".kdemo-surface-title", { hasText: "/DEV/FB0" })
      .first()
      .textContent()
  ) ?? "";
  const m = /pid (\d+)/i.exec(title);
  return m ? Number(m[1]) : null;
}

/** The newest batch toast's status text. */
function batchStatus(page: Page): Promise<string> {
  return page.getByTestId("exchange-batch-status").last().textContent().then((text) => text ?? "");
}

async function awaitHandoffAndRender(page: Page, canvas: Locator, pidBefore: number | null): Promise<void> {
  // The handler reports what it did, then the wrapper restarts DOOM.
  await expect.poll(() => batchStatus(page), { timeout: 90_000 }).toMatch(/^loading .+\.wad$/);
  await expect.poll(() => boundPid(page), { timeout: 90_000 }).not.toBe(pidBefore);
  await expect.poll(() => distinctColors(canvas), {
    timeout: 90_000,
    intervals: [1_000, 2_000, 3_000],
  }).toBeGreaterThan(4);
}

test("Load WAD sends the WAD to the computer, which restarts DOOM with it", async ({ page }) => {
  test.setTimeout(300_000);
  const canvas = await bootDoomOrSkip(page);
  const pidBefore = await boundPid(page);
  expect(pidBefore).not.toBeNull();

  // The image's exchange hint labels the button; the guest decides the rest.
  const button = page.getByTestId("fb-exchange-button");
  await expect(button).toBeVisible();
  await expect(button).toHaveText(/load wad/i);

  await page.getByTestId("fb-exchange-input").setInputFiles(wadPath);
  // A new process owns fb0 and is rendering. The wrapper starts it only after
  // the old instance exited and released fb0, otherwise it would hit EBUSY.
  await awaitHandoffAndRender(page, canvas, pidBefore);
  expect(await boundPid(page)).not.toBeNull();
  await expect(page.locator('[data-testid="exchange-batch-toast"][data-phase="failed"]')).toHaveCount(0);
});

test("dropping a WAD on the framebuffer loads it", async ({ page }) => {
  test.setTimeout(300_000);
  const canvas = await bootDoomOrSkip(page);
  const pidBefore = await boundPid(page);

  // Hand the bytes to the page as base64: the app's service worker intercepts
  // in-page fetch(), and a multi-MB numeric array is too heavy for evaluate.
  const wadBase64 = readFileSync(wadPath).toString("base64");
  const dataTransfer = await page.evaluateHandle((b64) => {
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    const dt = new DataTransfer();
    dt.items.add(new File([bytes], "custom.wad", { type: "application/octet-stream" }));
    return dt;
  }, wadBase64);

  const stage = page.locator(".kframebuffer-surface").first();
  await stage.dispatchEvent("dragover", { dataTransfer });
  await expect(page.getByTestId("fb-exchange-dropzone")).toBeVisible();

  await stage.dispatchEvent("drop", { dataTransfer });
  await awaitHandoffAndRender(page, canvas, pidBefore);
});

test("a file the doom rule does not take is saved and leaves the running WAD alone", async ({ page }) => {
  test.setTimeout(300_000);
  await bootDoomOrSkip(page);
  const pidBefore = await boundPid(page);

  // Wrong extension: the catch-all saves it.
  await page.getByTestId("fb-exchange-input").setInputFiles({
    name: "notes.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("not a wad"),
  });
  await expect.poll(() => batchStatus(page), { timeout: 60_000 }).toBe("saved to ~/Downloads/notes.txt");

  // Over the doom rule's 32 MiB limit: saved too, never loaded.
  await page.getByTestId("fb-exchange-input").setInputFiles({
    name: "huge.wad",
    mimeType: "application/octet-stream",
    buffer: Buffer.alloc(33 * 1024 * 1024, 1),
  });
  await expect.poll(() => batchStatus(page), { timeout: 90_000 }).toBe("saved to ~/Downloads/huge.wad");

  // DOOM was never signalled: same pid, still up.
  expect(await boundPid(page)).toBe(pidBefore);
});

test("dock buttons stay put when the game gains or loses focus", async ({ page }) => {
  test.setTimeout(300_000);
  const canvas = await bootDoomOrSkip(page);
  const badge = page.locator(".kdemo-surface-badge").first();
  const loadWad = page.getByTestId("fb-exchange-button");
  const unfocused = await loadWad.boundingBox();
  // Focus without clicking: a click on the canvas also locks the mouse.
  await canvas.focus();
  await expect(badge).toHaveText(/captured/i);
  const focused = await loadWad.boundingBox();
  // Clicking a dock button takes focus from the game, which changes the
  // badge's message; the button must still be where the pointer is.
  const chooser = page.waitForEvent("filechooser");
  await loadWad.click();
  await chooser;
  await expect(badge).toHaveText(/click to play/i);
  const opened = await loadWad.boundingBox();
  expect(focused?.x).toBe(unfocused?.x);
  expect(opened?.x).toBe(focused?.x);
});

test("the Doom computer starts with the full-width view and its status bar", async ({ page }) => {
  test.setTimeout(300_000);
  await bootDoomOrSkip(page);
  // Doom's own terminal is in raw mode while it plays; read the config it
  // started with from a shell of its own.
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  await page.getByRole("button", { name: "New terminal", exact: true }).click();
  const shell = page.locator(".kshell-terminal-slot:not([hidden]) .xterm-rows");
  const shellText = () => shell.evaluate((node) => node.textContent ?? "");
  await expect.poll(shellText, { timeout: 60_000 }).toMatch(/maker@[^:\s]+:[^\r\n]*\$\s*$/);
  await page.locator(".kshell-terminal-slot:not([hidden]) .xterm-screen").click();
  await page.keyboard.insertText("cat ~/.fdoom.tar/default.cfg");
  await page.keyboard.press("Enter");
  // screenblocks 10 is the full-width view with the status bar; Doom's own
  // default, 9, insets the view in a tiled border.
  await expect.poll(shellText, { timeout: 30_000 }).toContain("screenblocks 10");
});
