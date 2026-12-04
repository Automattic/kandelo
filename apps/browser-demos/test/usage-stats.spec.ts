/**
 * Anonymous usage counting in a real browser. Runs only under
 * playwright.usage-stats.config.ts, whose dev server turns counting on and
 * records every request body; no product image is needed.
 */
import { readFileSync } from "node:fs";
import type { Page } from "@playwright/test";
import { expect, test } from "../playwright-test";

const RECORDED = "/__usage-stats-test/recorded";
const catalog = JSON.parse(readFileSync(new URL("../../usage-stats/catalog.json", import.meta.url), "utf8")) as {
  schema: string;
  patterns: Record<string, string>;
  buckets: Record<string, { labels: string[] }>;
  events: Record<string, { props?: Record<string, string | string[]> }>;
};

interface Body { schema: string; events: { name: string; props?: Record<string, string> }[] }

async function recorded(page: Page): Promise<string[]> {
  return await (await page.request.get(RECORDED)).json() as string[];
}

/** Leave the page so it sends what it queued, then read what arrived. */
async function leaveAndRead(page: Page): Promise<Body[]> {
  await page.goto("about:blank");
  let bodies: string[] = [];
  await expect.poll(async () => (bodies = await recorded(page)).length, { timeout: 15_000 }).toBeGreaterThan(0);
  return bodies.map(body => JSON.parse(body) as Body);
}

function allowed(rule: string | string[], value: string): boolean {
  if (Array.isArray(rule)) return rule.includes(value);
  if (rule.startsWith("bucket:")) return catalog.buckets[rule.slice(7)]?.labels.includes(value) ?? false;
  const pattern = catalog.patterns[rule.slice(8)];
  return pattern !== undefined && new RegExp(pattern).test(value);
}

const loadApp = async (page: Page, path = "/") => {
  await page.goto(path, { referer: "https://jane-doe.example/private/notes?id=7" });
  await expect(page.locator("#kandelo-root")).toBeVisible();
};

/**
 * Open Help from the dock's More menu, or from the setup-error page, which
 * shows Help directly. Counting does not depend on the computer starting.
 * The "Preparing this computer…" page also has Help, but the app replaces
 * that page and its dialog when preparation ends, so wait until it has.
 */
async function openHelp(page: Page) {
  const help = page.getByRole("button", { name: "Help", exact: true });
  const more = page.getByRole("button", { name: "More", exact: true });
  const setupFailed = page.getByText("LiveKernelHost setup failed");
  await expect(more.or(setupFailed).first()).toBeVisible({ timeout: 60_000 });
  if (await more.isVisible()) await more.click();
  await help.click();
}

test.beforeEach(async ({ page }) => {
  await page.request.delete(RECORDED);
});

test("a page load sends only catalogued values and nothing from the address", async ({ page }) => {
  await loadApp(page, "/?share=secret-token#private-fragment");
  const bodies = await leaveAndRead(page);
  const events = bodies.flatMap(body => {
    expect(body.schema).toBe(catalog.schema);
    return body.events;
  });
  const names = events.map(event => event.name);
  expect(names).toContain("visit");
  expect(names).toContain("capability");
  expect(names).toContain("page.end");
  for (const event of events) {
    const spec = catalog.events[event.name];
    expect(spec, `catalogued event ${event.name}`).toBeDefined();
    for (const [prop, value] of Object.entries(event.props ?? {})) {
      const rule = spec!.props?.[prop];
      expect(rule, `${event.name}.${prop} is catalogued`).toBeDefined();
      expect(allowed(rule!, value), `${event.name}.${prop}=${value}`).toBe(true);
    }
  }
  const visit = events.find(event => event.name === "visit")!;
  // Engines differ in whether a navigation referrer reaches the page; either
  // way the referring host never leaves the browser.
  expect(["other", "direct"]).toContain(visit.props?.referrer);
  const raw = JSON.stringify(bodies);
  for (const leak of ["jane-doe", "private", "secret-token", "share=", "127.0.0.1", "localhost"]) {
    expect(raw, `request bodies contain "${leak}"`).not.toContain(leak);
  }
});

for (const signal of ["Global Privacy Control", "Do Not Track"] as const) {
  test(`${signal} stops all counting`, async ({ page }) => {
    await page.addInitScript(name => {
      if (name === "Global Privacy Control") Object.defineProperty(Navigator.prototype, "globalPrivacyControl", { get: () => true });
      else Object.defineProperty(Navigator.prototype, "doNotTrack", { get: () => "1" });
    }, signal);
    await loadApp(page);
    await openHelp(page);
    await expect(page.getByText("Your browser asks sites not to track it, so nothing is counted.")).toBeVisible();
    await page.goto("about:blank");
    // Nothing is queued, so there is nothing to wait for beyond a beacon's trip.
    await page.waitForTimeout(2_000);
    expect(await recorded(page)).toEqual([]);
  });
}

test("the Help dialog explains counting and its opt-out stops it", async ({ page }) => {
  await loadApp(page);
  await openHelp(page);
  await expect(page.getByRole("heading", { name: "Anonymous usage counts" })).toBeVisible();
  const toggle = page.getByLabel("Count my usage anonymously");
  await expect(toggle).toBeChecked();
  await toggle.uncheck();
  // A slow load may already have sent its first batch; only what follows
  // the opt-out matters. Opting out drops what this page had queued, and
  // the choice holds for the next load.
  await page.request.delete(RECORDED);
  await page.goto("about:blank");
  await loadApp(page);
  await page.goto("about:blank");
  await page.waitForTimeout(2_000);
  expect(await recorded(page)).toEqual([]);
});
