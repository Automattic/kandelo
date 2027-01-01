// The panes must fill the space above the dock.
//
// A wrapper div added around the app content (to carry `inert` during a
// computer switch) sat between `.kapp` (a flex container) and `.kmain`
// (`flex: 1`). That made `.kmain` size to its content instead of filling, so
// the terminal fitted to about two characters wide and the web preview
// rendered as a small box in the corner. Nothing else caught it: the panes
// were present, visible, and hit-testable -- just tiny.

import { expect } from "../playwright-test";
import { test } from "./support/persistent-page";

const appUrl = (path: string): string => {
  const baseUrl = process.env.KANDELO_TEST_BASE_URL;
  return baseUrl ? new URL(path, baseUrl).href : path;
};

test("the terminal fills the width and height above the dock @slow", async ({
  page,
}) => {
  test.setTimeout(400_000);
  await page.setViewportSize({ width: 1280, height: 800 });

  await page.goto(appUrl("/"), { waitUntil: "domcontentloaded" });
  await expect(page.locator(".xterm-rows").first()).toBeVisible({
    timeout: 240_000,
  });

  const measured = await page.evaluate(() => {
    const box = (selector: string) => {
      const element = document.querySelector(selector);
      if (!element) return null;
      const rect = element.getBoundingClientRect();
      return { width: rect.width, height: rect.height };
    };
    return {
      viewportWidth: window.innerWidth,
      main: box(".kmain"),
    };
  });

  // `.kmain` spans the viewport rather than collapsing to its content.
  expect(measured.main?.width).toBe(measured.viewportWidth);

  // The terminal itself is wide enough for real output. The regression left
  // this near a single character, so a generous floor still catches it while
  // staying robust to fonts and padding. The terminal opens 80 columns wide and
  // takes the size of its pane a frame or two after it is first visible.
  await expect(async () => {
    const screen = await page.locator(".xterm-screen").first().boundingBox();
    expect(screen?.width ?? 0).toBeGreaterThan(measured.viewportWidth * 0.8);
    expect(screen?.height ?? 0).toBeGreaterThan(300);
  }).toPass({ timeout: 10_000 });
});
