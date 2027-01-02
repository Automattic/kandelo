// A real switch between two computers that share one VFS image. Unit tests
// cannot prove this: which pane is mounted during a switch is chosen at
// runtime, so a correctly-built overlay can still be invisible.

import { expect, test } from "../playwright-test";
import { configureNewComputer } from "./support/computer-library";

const appUrl = (path: string): string => {
  const baseUrl = process.env.KANDELO_TEST_BASE_URL;
  return baseUrl ? new URL(path, baseUrl).href : path;
};

test("a computer switch shows teardown then load progress @slow", async ({
  browserName,
  context,
  page,
}) => {
  test.skip(browserName !== "chromium", "needs CDP network emulation");
  test.setTimeout(400_000);

  await page.goto(appUrl("/"), { waitUntil: "domcontentloaded" });
  await expect(page.locator(".xterm-rows").first()).toBeVisible({
    timeout: 240_000,
  });

  // Throttle before the second boot so the image load is observable.
  const cdp = await context.newCDPSession(page);
  await cdp.send("Network.enable");
  await cdp.send("Network.emulateNetworkConditions", {
    offline: false,
    latency: 40,
    downloadThroughput: (4 * 1024 * 1024) / 8,
    uploadThroughput: (1 * 1024 * 1024) / 8,
  });

  const headlines: string[] = [];
  await page.exposeFunction("__recordHeadline", (text: string) => {
    if (text && headlines.at(-1) !== text) headlines.push(text);
  });
  // Sample the rendered headline each frame so a short teardown phase is
  // observable before the throttled download replaces it.
  await page.evaluate(() => {
    function recordHeadline() {
      const headline = document.querySelector(".kmprogress-headline");
      if (headline) {
        void (window as unknown as {
          __recordHeadline: (text: string) => Promise<void>;
        }).__recordHeadline(headline.textContent ?? "");
      }
      requestAnimationFrame(recordHeadline);
    }
    requestAnimationFrame(recordHeadline);
  });

  await configureNewComputer(page, "node");
  await page.getByRole("button", { name: "Create and boot", exact: true }).click();

  await expect(page.getByRole("status").getByRole("progressbar", {
    name: /^Downloading .+ image$/,
  })).toBeVisible({ timeout: 30_000 });

  // toBeVisible() does not consider occlusion. The gallery pane that started
  // this switch is still open at this point (closeDockPane() only runs after
  // applyBootDescriptor resolves), so this is exactly the case where a
  // lower-stacked overlay would be painted under the dock and invisible to
  // the user despite having a non-zero, non-hidden box. Hit-test instead.
  const occluded = await page.evaluate(() => {
    const card = document.querySelector(".kmprogress-card");
    if (!card) return "no card";
    // The app marks its main content (including a modally-covering gallery
    // pane) `inert` while a switch is in flight, so a keyboard/AT user cannot
    // reach a computer that is gone. Chromium's hit-testing excludes inert
    // subtrees entirely, so elementFromPoint "sees through" an inert pane
    // straight to whatever is behind it -- even when that pane is fully
    // covering the point on screen. Lift inertness for this synchronous
    // check only: nothing repaints and nothing becomes interactively
    // reachable in between removing and restoring the attribute, so this
    // never changes what a real user could do.
    const inertHosts = Array.from(document.querySelectorAll("[inert]"));
    for (const host of inertHosts) host.removeAttribute("inert");
    try {
      const r = card.getBoundingClientRect();
      const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return hit && card.contains(hit) ? null : (hit?.className ?? "unknown");
    } finally {
      for (const host of inertHosts) host.setAttribute("inert", "");
    }
  });
  expect(occluded, "something is painted over the progress card").toBeNull();

  await expect(page.locator(".xterm-rows").first()).toBeVisible({
    timeout: 240_000,
  });
  await expect(page.locator(".kmprogress-card")).toHaveCount(0);

  const firstUnloading = headlines.findIndex((h) => h.startsWith("Unloading"));
  const firstDownload = headlines.findIndex((h) => h.startsWith("Downloading "));

  expect(firstUnloading, `headlines seen: ${JSON.stringify(headlines)}`)
    .toBeGreaterThanOrEqual(0);
  expect(firstDownload, `headlines seen: ${JSON.stringify(headlines)}`)
    .toBeGreaterThanOrEqual(0);
  // Teardown precedes the load: the outgoing computer is destroyed before the
  // incoming image is read. Asserting only presence would pass if the two
  // phases were emitted in the wrong order.
  expect(firstUnloading, `headlines seen: ${JSON.stringify(headlines)}`)
    .toBeLessThan(firstDownload);

  // A degraded headline that kept the right prefix but lost its subject
  // (e.g. "Unloading" with nothing after it) must not pass. Do not hard-code
  // a specific computer or image name here -- the roster can change -- but
  // require a non-empty subject after the verb.
  expect(headlines[firstUnloading]).toMatch(/^Unloading \S/);
  expect(headlines[firstDownload]).toMatch(/^Downloading \S.* image$/);
});
