import type { BrowserContext, Page } from "@playwright/test";

const MAC = process.platform === "darwin";

/**
 * The clipboard of the person in front of the page, and the keys with which
 * they copy and paste on this computer.
 *
 * In Chromium it is the browser's own clipboard. Headless Chromium keeps one
 * of its own, so a test does not touch the clipboard of whoever runs it.
 *
 * Playwright can neither grant the clipboard in Firefox and WebKit nor promise
 * that a paste there does not read the real one. So `simulated` stands in for
 * the browser: the events of the keys and of the paste are made by the page,
 * and a clipboard of the test's own takes what the page writes. What no test
 * covers there is the browser's part: whether it fires `paste` for the keys,
 * and whether it lets the page write after the keys or a click.
 */
export async function hostClipboard(page: Page, context: BrowserContext, browserName: string) {
  const simulated = browserName !== "chromium";
  if (simulated) {
    await page.evaluate(() => {
      let held = "";
      const clipboard = {
        async write([item]: ClipboardItem[]) { held = await (await item!.getType("text/plain")).text(); },
        async writeText(text: string) { held = text; },
        async readText() { return held; },
      };
      Object.defineProperty(navigator, "clipboard", { value: clipboard, configurable: true });
    });
  } else {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  }
  const press = async (key: "c" | "v", paste: boolean) => {
    const code = `Key${key.toUpperCase()}`;
    if (!simulated) {
      await page.keyboard.press(MAC ? `Meta+${code}` : `Control+Shift+${code}`);
      return;
    }
    await page.evaluate(([mac, code, key, paste]) => {
      const target = document.activeElement ?? document.body;
      const mods = mac ? { metaKey: true } : { ctrlKey: true, shiftKey: true };
      const down = (type: string, init: KeyboardEventInit) =>
        target.dispatchEvent(new KeyboardEvent(type, { bubbles: true, cancelable: true, ...init }));
      const holds = mac ? [["MetaLeft", "Meta"]] : [["ControlLeft", "Control"], ["ShiftLeft", "Shift"]];
      for (const [code, key] of holds) down("keydown", { code, key, ...mods });
      down("keydown", { code, key: mac ? key : key.toUpperCase(), ...mods });
      if (paste) {
        void navigator.clipboard.readText().then((text) => {
          const event = new Event("paste", { bubbles: true, cancelable: true });
          const clipboardData = { getData: (type: string) => (type === "text/plain" ? text : "") };
          target.dispatchEvent(Object.defineProperty(event, "clipboardData", { value: clipboardData }));
        });
      }
      // A Mac tells of no release of a letter while Cmd is down.
      if (!mac) down("keyup", { code, key: key.toUpperCase(), ...mods });
      for (const [code, key] of holds.reverse()) down("keyup", { code, key });
    }, [MAC, code, key, paste] as const);
  };
  return {
    simulated,
    read: () => page.evaluate(() => navigator.clipboard.readText()),
    write: (text: string) => page.evaluate((text) => navigator.clipboard.writeText(text), text),
    /** Press this computer's keys for copy in a terminal: Cmd+C, or Ctrl+Shift+C. */
    copy: () => press("c", false),
    /** The same for paste: Cmd+V, or Ctrl+Shift+V. */
    paste: () => press("v", true),
  };
}
