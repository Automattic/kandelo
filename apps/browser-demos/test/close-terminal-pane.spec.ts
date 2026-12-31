import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";

// The shell hears from the kernel that its terminal is gone, and tells its
// jobs. The page only closes the terminal.
test("closing a terminal's pane ends its shell and jobs, but not a disowned one", async ({ page }) => {
  test.setTimeout(240_000);
  const prompt = () => expect(page.locator(".kshell-host:visible .xterm-rows").first())
    .toContainText(/maker@[^:\s]+:[^\r\n]*\$ ?/, { timeout: 120_000 });
  await page.goto("/pages/kandelo/?profile=shell");
  await prompt();
  await page.getByRole("button", { name: "New terminal", exact: true }).click();
  await prompt();
  // Typed, so that they are jobs of the shell of this terminal.
  await page.locator(".xterm-helper-textarea:visible").focus();
  await page.keyboard.type("echo $$ >/tmp/shell; sleep 1001 & echo $! >/tmp/job");
  await page.keyboard.press("Enter");
  await page.keyboard.type("sleep 1002 & echo $! >/tmp/kept; disown; printf 'STAR%s\\n' TED");
  await page.keyboard.press("Enter");
  await expect(page.locator(".kshell-host:visible .xterm-rows").first()).toContainText("STARTED", { timeout: 30_000 });
  await page.getByRole("button", { name: /^Close TTY/i }).last().click();
  await prompt();
  await runTerminalCommand(page,
    "while kill -0 $(cat /tmp/shell) || kill -0 $(cat /tmp/job); do sleep 0.1; done 2>/dev/null; kill $(cat /tmp/kept) && echo KEPT", "KEPT");
});
