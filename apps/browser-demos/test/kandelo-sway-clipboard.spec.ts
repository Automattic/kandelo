/**
 * Copy and paste between the person's own clipboard and the Sway desktops,
 * through the whole path: keys on the page, /dev/kandelo/clipboard, kclipd,
 * Sway's selection and foot. `support/host-clipboard.ts` says what stands in
 * for the browser in Firefox and WebKit.
 */
import { test } from "./support/persistent-page";
import { expect, type Page } from "../playwright-test";
import { gotoComputer, waitForComputerBootInput } from "./support/kandelo-computer";
import { setInternalsOpen } from "./support/dock";
import { hostClipboard } from "./support/host-clipboard";
import { typePhysicalText } from "./support/physical-typing";
import { waitForSwayFootPrompt } from "./support/sway-foot-prompt";

test.use({ headless: true });

const canvas = (page: Page) => page.locator(".kcomputer-view-primary-slot:not(.is-hidden) .kmodeset-canvas").first();

/** Wait until the desktop has started its clipboard agent. */
async function agent(page: Page) {
  await expect(page.locator(".kcomputer-view-primary .kmodeset-surface"))
    .toHaveAttribute("data-clipboard-agent", "true", { timeout: 180_000 });
  await expect(canvas(page)).toBeVisible();
  await canvas(page).focus();
}

/** Wait for the page's log to say that the desktop took a paste of `length`. */
async function delivered(page: Page, length: number) {
  await setInternalsOpen(page, true);
  await expect.poll(async () => (await page.locator(".ksys-line").allInnerTexts()).join("\n"), { timeout: 30_000 })
    .toContain(`clipboard: paste of ${length} characters delivered to the guest`);
  await setInternalsOpen(page, false);
}

async function startDesktop(page: Page, profile: string) {
  await gotoComputer(page, profile);
  await waitForComputerBootInput(page);
  await agent(page);
}

/** foot's own way to set the clipboard without a key of the person (OSC 52).
 *  Made beforehand, because base64 is fetched when it is first used. */
const MAKE_COPY = "printf '\\033]52;c;%s\\007' \"$(base64 -w0 /tmp/clip)\" > /tmp/copy\n";
/** It waits for a key, so that the page can begin to listen first. */
const SEND_COPY = "read -rsn1; cat /tmp/copy\n";

test("text goes between the person's clipboard and foot in Sway, both ways", async ({ page, context, browserName }) => {
  test.setTimeout(600_000);
  await startDesktop(page, "sway");
  const clipboard = await hostClipboard(page, context, browserName);
  const ready = () => waitForSwayFootPrompt(page, canvas(page), 1, 180_000, { bare: true });
  /** The shell has done what it was told, and waits on an empty screen, where
   *  `ready` looks for its prompt. */
  const prompt = async () => {
    await typePhysicalText(page, "clear\n", { delay: 20 });
    await ready();
  };
  /** Start `command` on an empty screen, and wait until it is the one that
   *  reads the keys. It shows this by a prompt of its own, which counts only
   *  after the line that starts it was on the screen. */
  const start = async (command: string) => {
    await typePhysicalText(page, `(printf '\\033[H\\033[2Jbash-5.2$ '; ${command})`, { delay: 20 });
    await waitForSwayFootPrompt(page, canvas(page), 1, 180_000, { bare: false });
    await page.keyboard.press("Enter");
    await ready();
  };
  await ready();

  // Three lines with a Windows line end, a tab and characters beyond ASCII.
  const text = "erste Zeile\r\nGrüße, 漢字, 👩‍💻\n\tthird";
  // A paste that comes before `head` runs is one for bash, which asks foot to
  // put marks around it.
  await start("head -n 3 > /tmp/clip");
  await clipboard.write(text);
  await clipboard.paste();
  // The Enter waits behind the paste, then ends the last line.
  await page.keyboard.press("Enter");
  await typePhysicalText(page, MAKE_COPY, { delay: 20 });
  await prompt();
  await expect(page.getByTestId("kms-paste-error")).toHaveCount(0);

  // The same text back. foot has nothing selected, so the copy keys only make
  // the page listen; the program then sets the clipboard.
  await clipboard.write("before");
  await typePhysicalText(page, SEND_COPY, { delay: 20 });
  await clipboard.copy();
  await page.keyboard.press("KeyX");
  await expect.poll(clipboard.read, { timeout: 10_000 }).toBe(`${text.replace("\r\n", "\n")}\n`);

  // Text selected in foot: search for it in the scrollback, and copy.
  await prompt();
  await typePhysicalText(page, "echo picked-from-foot\n", { delay: 20 });
  await page.keyboard.press("Control+Shift+KeyR");
  await typePhysicalText(page, "picked-from-foot\n", { delay: 20 });
  await clipboard.copy();
  await expect.poll(clipboard.read, { timeout: 10_000 }).toBe("picked-from-foot");

  // A copy that no key asked for is offered, and nothing else happens to the
  // person's clipboard. foot has no menu, so the program copies by itself.
  const offer = page.getByTestId("kms-desktop-copy");
  await expect(offer).toHaveCount(0);
  await typePhysicalText(page, SEND_COPY, { delay: 20 });
  await page.keyboard.press("KeyX");
  await expect(offer).toBeVisible({ timeout: 30_000 });
  expect(await clipboard.read()).toBe("picked-from-foot");
  await offer.getByRole("button", { name: "Copy to your device" }).click();
  await expect.poll(clipboard.read, { timeout: 10_000 }).toBe(`${text.replace("\r\n", "\n")}\n`);
  await expect(offer).toHaveCount(0);
  await expect(canvas(page)).toBeFocused();
  // One that nobody takes goes away by itself, and changes nothing. The click
  // left the desktop's pointer over the title bar, which the prompt is read by.
  await page.mouse.move(640, 400);
  await prompt();
  await typePhysicalText(page, SEND_COPY, { delay: 20 });
  await clipboard.write("mine");
  await page.keyboard.press("KeyX");
  await expect(offer).toBeVisible({ timeout: 30_000 });
  await expect(offer).toHaveCount(0, { timeout: 20_000 });
  expect(await clipboard.read()).toBe("mine");
  await prompt();

  // Ctrl+C stays the interrupt, and copies nothing.
  await start("while :; do sleep 1; done");
  await page.keyboard.press("Control+KeyC");
  await prompt();
  await typePhysicalText(page, "echo still-here > /tmp/clip\n", { delay: 20 });
  expect(await clipboard.read()).toBe("mine");

  // Without its agent the computer says so, and the paste's keys go nowhere.
  await typePhysicalText(page, "for p in /proc/[0-9]*; do [ \"$(cat $p/comm)\" = kclipd ] && kill ${p#/proc/}; done\n", { delay: 20 });
  await prompt();
  await clipboard.write("echo lost > /tmp/clip\n");
  await expect.poll(async () => {
    await clipboard.paste();
    return page.getByTestId("kms-paste-error").count();
  }, { timeout: 30_000, intervals: [1_000] }).toBe(1);
  await expect(page.getByTestId("kms-paste-error"))
    .toContainText("Paste failed: the clipboard agent is not running in this computer");
});

test("Sway with SFWBar shares the clipboard, too", async ({ page, context, browserName }) => {
  test.setTimeout(420_000);
  await startDesktop(page, "sway-sfwbar");
  const clipboard = await hostClipboard(page, context, browserName);
  await clipboard.write("for the panel's desktop");
  await clipboard.paste();
  await delivered(page, 23);
  await expect(page.getByTestId("kms-paste-error")).toHaveCount(0);
});

test("a Sway that is started in a running computer shares the clipboard", async ({ page, context, browserName }) => {
  test.setTimeout(420_000);
  await gotoComputer(page, "shell");
  await waitForComputerBootInput(page);
  const clipboard = await hostClipboard(page, context, browserName);
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  const panel = page.getByRole("region", { name: "Installed activities" });
  await panel.getByRole("button", { name: "Demos", exact: true }).click();
  await panel.locator('[data-image-activity="sway"]').getByRole("button", { name: "Start", exact: true }).click();
  await agent(page);
  await clipboard.write("for a later desktop");
  await clipboard.paste();
  await delivered(page, 19);
  await expect(page.getByTestId("kms-paste-error")).toHaveCount(0);
});
