import { setInternalsOpen } from "./support/dock";
import { expect, type Locator, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoComputerOrSkip } from "./support/kandelo-computer";
import { QUAKE_ZIP_URL } from "../../../web-libs/kandelo-session/src/demo-guides";

// The quake demo's launcher opens id's original shareware archive
// (quake106.zip, ~9 MB), a file of the image that the kernel fetches when it is
// first read. The computer then extracts id1/pak0.pak from it in-place with real
// tools before the software renderer paints anything. If the archive mirror is
// unreachable (offline CI), the demo genuinely cannot run, so skip rather than
// fail — the same policy the doom demo uses for its WAD.
let archiveReachable = false;

test.beforeAll(async () => {
  try {
    const res = await fetch(QUAKE_ZIP_URL, { method: "HEAD" });
    archiveReachable = res.ok;
  } catch {
    archiveReachable = false;
  }
});

/** Count distinct RGB colors in the framebuffer canvas (a blank/1-color frame
 *  returns 1). The framebuffer pane is a same-thread 2d canvas, so getImageData
 *  is reliable here (unlike the OffscreenCanvas KMS pane). */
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

async function syslogText(page: Page): Promise<string> {
  const lines = await page.locator(".ksys-line").allInnerTexts();
  return lines.join("\n");
}

async function setInternals(page: Page, open: boolean) {
  await setInternalsOpen(page, open);
}

// Both budgets run the same computer. `memoryProfile` is the dev override that
// reproduces a host's address-space budget on any browser
// (apps/browser-demos/pages/kandelo/kernel-host/live-setup.ts): undefined lets
// the page detect its own, and "constrained" forces the 256 MiB-per-process
// budget browsers select on small-reservation-pool devices such as iOS.
//
// The constrained case is a regression guard, not a variation for its own
// sake. TyrQuake allocates its whole heap in one malloc and upstream defaults
// that heap to 256 MiB, which under this budget IS the entire process address
// space -- so the engine died with "Allocation of 268435456 byte heap failed"
// before drawing a frame, on iOS only. It now sizes the heap from RLIMIT_AS.
const BUDGETS = [
  ["this host's own budget", undefined],
  ["the constrained (iOS) budget", "constrained"],
] as const;

for (const [budgetLabel, memoryProfile] of BUDGETS) {
  test(`Kandelo quake software demo boots the shareware first scene under ${budgetLabel}`, async ({
    page,
  }) => {
    // Generous: fetching the 9 MB archive and extracting the 18 MB pak with lha
    // in-wasm before the engine paints its first frame takes minutes.
    test.setTimeout(600_000);
    test.skip(
      !archiveReachable,
      "quake106.zip mirror unreachable (offline) — demo can't run",
    );

    const consoleErrors: string[] = [];
    page.on("console", (msg) => {
      if (msg.type() === "error") consoleErrors.push(msg.text());
    });
    page.on("pageerror", (err) => consoleErrors.push(`pageerror: ${err.message}`));

    await gotoComputerOrSkip(page, "quake", {
      search: memoryProfile === undefined ? {} : { memoryProfile },
    });
    await setInternals(page, true);

    // The launch wrapper is what the computer runs; it extracts the pak, then
    // execs the engine. Confirm the computer launched the demo command.
    try {
      await expect
        .poll(() => syslogText(page), { timeout: 120_000 })
        .toMatch(/running \/usr\/bin\/quake/);
    } catch (e) {
      console.log("SYSLOG:\n" + (await syslogText(page)));
      console.log("CONSOLE ERRORS:\n" + consoleErrors.join("\n"));
      console.log("BODY:\n" + (await page.locator("body").innerText().catch(() => "")));
      throw e;
    }

    // Close Internals so its popover stops intercepting pointer events over the
    // framebuffer canvas.
    await setInternals(page, false);

    const canvas = page.locator("canvas.kframebuffer-canvas").first();
    await expect(canvas).toBeVisible({ timeout: 300_000 });

    // Satisfy the browser audio-autoplay gesture and give the framebuffer focus.
    await canvas.click();

    // The real proof: after fetch (~9 MB) + in-computer extraction + engine load,
    // the software renderer paints a colored scene (id logo / menu / level).
    // A blank or single-color canvas means nothing rendered.
    await expect
      .poll(() => distinctColors(canvas), {
        timeout: 240_000,
        intervals: [2_000, 3_000, 5_000],
      })
      .toBeGreaterThan(8);

    // Drive keys through the framebuffer keyboard path and confirm the engine
    // keeps rendering (input reaches the game; no crash). Enter is a regression
    // guard: its Linux keycode is 28 (0x1C = the tty VQUIT control char), so
    // before in_fbdev put stdin in raw mode the tty turned Enter into SIGQUIT and
    // killed the engine. ESC then toggles the menu.
    await page.keyboard.press("Enter");
    await page.keyboard.press("Escape");
    await expect
      .poll(() => distinctColors(canvas), { timeout: 30_000 })
      .toBeGreaterThan(8);

    // The computer must not have reported a failed launch or an early exit.
    const sys = await syslogText(page);
    expect(sys).not.toMatch(/quake.*failed/i);
    expect(sys).not.toMatch(/quake exited/i);

    // Quit from the game's own menu, which only a keyboard can. Escape leads
    // to the main menu on its first entry, Up wraps to its last, Quit, and y
    // confirms. From the game or from a menu's page this can take two rounds,
    // because there Escape only closes the menu or leaves the page.
    const running = page.locator(".kdemo-surface-title", { hasText: /pid \d+/ });
    await expect(running).toHaveCount(1);
    await canvas.focus();
    await expect(async () => {
      for (const key of ["Escape", "ArrowUp", "Enter", "y"]) await page.keyboard.press(key, { delay: 100 });
      await expect(running).toHaveCount(0, { timeout: 5_000 });
    }).toPass({ timeout: 60_000 });
  });
}
