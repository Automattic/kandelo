/**
 * A new computer with a website runs its image as it was built. The page tells
 * it only the site's address, in each request, and how many PHP processes this
 * device can hold, at each boot.
 *
 * Runs against the partial image of this worktree, when that one has a website
 * (`./run.sh partial wordpress-family`, `wordpress`, `lamp` or `web-stack`).
 */
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect, type Page } from "../playwright-test";
import { computerAppPrefix, previewFrame } from "./support/kandelo-computer";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";
import { loginToWordPress } from "./support/wordpress-login";

const demo = resolve(import.meta.dirname, "../../../local-binaries/partial/demo.json");
const profiles: Record<string, unknown> = existsSync(demo) ? JSON.parse(readFileSync(demo, "utf8")).profiles ?? {} : {};
const SITES = [
  { profile: "wordpress-sqlite", title: "WordPress SQLite", page: /WordPress on Kandelo|Hello world/i, wordpress: true },
  { profile: "wordpress-mariadb", title: "WordPress MariaDB", page: /WordPress on Kandelo|Hello world/i, wordpress: true },
  { profile: "nginx-php", title: "nginx + PHP", page: /Kandelo SQLite demo/i, wordpress: false },
].filter(site => site.profile in profiles);

test.skip(SITES.length === 0, "this worktree's partial image has no website");
test.use({ actionTimeout: 30_000 });

async function running(page: Page) {
  const status = page.locator(".kdock-status-text");
  await expect(status).toHaveAttribute("data-status", /^(running|error)$/, { timeout: 180_000 });
  if (await status.getAttribute("data-status") === "error") throw new Error(await page.locator("body").innerText());
}

async function expectPhpWorkers(page: Page, workers: number) {
  await page.getByRole("button", { name: "Terminal", exact: true }).click();
  // Logging in discards what was typed before the first prompt.
  await expect.poll(() => page.locator(".kshell-host:visible .xterm-rows").first().textContent(), { timeout: 60_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);
  // The pool's processes and their parent.
  const { output } = await runTerminalCommand(page, "ps -A -o args= | grep -c '[p]hp-fpm'");
  expect(output.trim()).toBe(String(workers + 1));
}

for (const site of SITES) {
  test(`${site.profile} serves its first page, and opens again with this device's number of PHP workers`, async ({ page }) => {
    test.setTimeout(600_000);
    await page.goto(`/?vfs=%2F%40kandelo-partial%2Fimage.kandelo-disk&profile=${site.profile}`);
    await running(page);
    const prefix = await computerAppPrefix(page, site.title);
    const frame = previewFrame(page, site.title);
    await expect(frame.locator("body")).toContainText(site.page, { timeout: 240_000 });
    if (site.wordpress) {
      // Every address that WordPress writes into a page is the public one.
      const addresses = await frame.locator("html").evaluate(html =>
        [...html.querySelectorAll<HTMLLinkElement>("link[rel=stylesheet][href]")].map(link => link.href)
          .concat([...html.querySelectorAll<HTMLAnchorElement>("a[rel=home], .wp-block-site-title a")].map(link => link.href)));
      const root = new URL(prefix, page.url()).href;
      expect(addresses.length).toBeGreaterThan(0);
      for (const address of addresses) expect(`${address}/`.startsWith(root), address).toBe(true);
      await loginToWordPress(frame, prefix);
    }
    await expectPhpWorkers(page, 6);

    // The same disk on a device with less memory, such as a phone.
    const url = new URL(page.url());
    url.searchParams.set("memoryProfile", "constrained");
    // Playwright loses Firefox's main frame when this page, with the
    // nginx + PHP preview open, loads its own address again. The page itself
    // runs (its preview frame can still read it), so leave it first.
    await page.goto("about:blank");
    await page.goto(url.href);
    await running(page);
    await expect(previewFrame(page, site.title).locator("body")).toContainText(site.page, { timeout: 240_000 });
    await expectPhpWorkers(page, 4);
  });
}
