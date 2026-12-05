/**
 * A booted computer counted end to end: browser, real PHP collector, real
 * MariaDB. Runs only under playwright.usage-stats-collector.config.ts, which
 * documents its local requirements.
 */
import { existsSync } from "node:fs";
import { resolve } from "node:path";
import type { Page } from "@playwright/test";
import { expect, test } from "../playwright-test";

const partial = resolve(import.meta.dirname, "../../../local-binaries/partial/partial.json");
test.skip(!existsSync(partial), "no partial image is built in this worktree (./run.sh partial shell)");

const IMAGE = "/@kandelo-partial/image.kandelo-disk";
const COLLECTOR = `http://127.0.0.1:${process.env.KANDELO_USAGE_STATS_COLLECTOR_PORT}`;
type Row = { name: string; value: string; count: number };

const counters = async (): Promise<Row[]> => await (await fetch(`${COLLECTOR}/counters`)).json() as Row[];
const count = (rows: Row[], name: string, value = "") =>
  rows.find(row => row.name === name && row.value === value)?.count ?? 0;

async function bootPartial(page: Page) {
  await page.goto(`/?vfs=${encodeURIComponent(IMAGE)}`);
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 300_000 });
}

test("a booted computer and its actions reach the database as daily counters", async ({ page }) => {
  await bootPartial(page);
  await page.getByRole("button", { name: "New terminal" }).click();
  // Leaving sends the queue; the reload is a second page load whose computer
  // now comes from browser storage instead of a download.
  await page.reload();
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 300_000 });
  await page.goto("about:blank");
  await expect.poll(async () => count(await counters(), "visit"), { timeout: 30_000 }).toBe(2);

  const rows = await counters();
  expect(count(rows, "visit:referrer", "direct")).toBe(2);
  expect(count(rows, "computer.created:source", "page_load")).toBe(1);
  // A partial image is not a built-in template, and its address is not sent.
  expect(count(rows, "computer.created:template", "custom")).toBe(1);
  expect(count(rows, "computer.custom_image:location", "same_origin")).toBe(1);
  expect(count(rows, "boot.completed")).toBe(2);
  expect(count(rows, "boot.completed:image", "download")).toBe(1);
  expect(count(rows, "boot.completed:image", "opfs")).toBe(1);
  expect(count(rows, "terminal.created:via", "dock")).toBe(1);
  expect(count(rows, "page.end")).toBeGreaterThanOrEqual(1);
  expect(count(rows, "boot.failed")).toBe(0);
  for (const row of rows) {
    expect(`${row.name}=${row.value}`).not.toMatch(/kandelo-partial|image\.vfs|127\.0\.0\.1|localhost/);
  }
});
