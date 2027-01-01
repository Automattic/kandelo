// The Syscalls tab of the Internals panel shows the calls of the computer that
// runs, and nothing of the one that ran before it.

import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { bootStoredComputer, currentComputerMetadata } from "./support/computer-library";
import { clickDockTool } from "./support/dock";
import { gotoComputerOrSkip } from "./support/kandelo-computer";
import { runTerminalCommand } from "./support/terminal-command";

const rows = (page: Page) => page.getByRole("dialog", { name: "Internals", exact: true }).locator(".ktable tbody tr");

async function openTab(page: Page): Promise<void> {
  await clickDockTool(page, "Internals", { timeout: 120_000 });
  await page.getByRole("tab", { name: "Syscalls", exact: true }).click();
}

/** A program opens `path`, and the tab shows it, with its process and a time. */
async function expectCallShown(page: Page, path: string): Promise<void> {
  await runTerminalCommand(page, `cat ${path}`);
  const row = rows(page).filter({ hasText: `"${path}"` }).first();
  await expect(row).toBeVisible({ timeout: 30_000 });
  await expect(row.locator("td")).toHaveText([/^\+\d+\.\d{6}$/, /^\d+$/, /^open(at)?\(.*\)$/]);
}

test("the Syscalls tab shows the live calls of the computer that runs", async ({ page }) => {
  test.setTimeout(480_000);
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await gotoComputerOrSkip(page, "shell");
  await runTerminalCommand(page, "echo first");
  const first = await currentComputerMetadata(page);
  await gotoComputerOrSkip(page, "shell");
  await runTerminalCommand(page, "echo second");
  expect((await currentComputerMetadata(page)).id).not.toBe(first.id);

  await openTab(page);
  await expect(rows(page)).toHaveCount(0);
  await expect(page.getByText("No calls yet.")).toBeVisible();
  await expectCallShown(page, "/etc/hostname");

  // The Library closes the panel, and the page changes to the first computer.
  await page.getByRole("button", { name: "Library", exact: true }).click();
  await bootStoredComputer(page, first.id);
  await expect.poll(() => new URL(page.url()).searchParams.get("computer"), { timeout: 240_000 }).toBe(first.id);
  await runTerminalCommand(page, "echo first again");
  await openTab(page);
  await expectCallShown(page, "/etc/passwd");
  await expect(rows(page).filter({ hasText: '"/etc/hostname"' })).toHaveCount(0);

  await page.getByRole("button", { name: "Recording", exact: true }).click();
  await expect(page.getByRole("button", { name: "Paused", exact: true })).toBeVisible();
  await runTerminalCommand(page, "cat /etc/group");
  await expect(rows(page).filter({ hasText: '"/etc/group"' })).toHaveCount(0);
  expect(errors).toEqual([]);
});
