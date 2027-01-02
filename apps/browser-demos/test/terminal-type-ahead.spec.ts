import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { gotoComputer } from "./support/kandelo-computer";

// The terminal takes the keyboard as soon as it is drawn, and its shell is
// attached a moment later. The command is typed right in between: in the same
// turn in which the input field appears.
test("text typed before the shell is attached reaches the shell", async ({ page }) => {
  test.setTimeout(240_000);
  await page.addInitScript(() => {
    const typed = new WeakSet<Element>();
    new MutationObserver(() => {
      const input = document.querySelector(".xterm-helper-textarea");
      if (!input || typed.has(input)) return;
      typed.add(input);
      input.dispatchEvent(new InputEvent("input", { data: "echo early-$((6 * 7))\r", inputType: "insertText", bubbles: true }));
    }).observe(document, { childList: true, subtree: true });
  });
  await gotoComputer(page, "shell");
  await expect(page.locator(".kshell-host:visible .xterm-rows").first()).toContainText("early-42", { timeout: 60_000 });
});
