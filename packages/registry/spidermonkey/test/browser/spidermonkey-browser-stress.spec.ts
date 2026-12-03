import { test, expect } from "../../../../../tests/playwright-test";

test("repeated /usr/bin/js browser launches stay compact and do not leak processes", async ({ page }) => {
  await page.goto("/");
  await page.waitForFunction(
    () => {
      const status = document.getElementById("status");
      return status && (status.textContent === "done" || status.textContent === "error");
    },
    { timeout: 180_000 },
  );

  const status = await page.locator("#status").textContent();
  const stderr = await page.locator("#stderr").textContent();
  const resultsText = await page.locator("#results").textContent();
  if (status === "error") {
    console.log("STDERR:", stderr);
    console.log("RESULTS:", resultsText);
  }

  expect(status).toBe("done");
  const results = JSON.parse(resultsText!);
  expect(results.iterations).toBe(7);
  expect(results.maxObservedMemoryBytes).toBeLessThan(512 * 1024 * 1024);
  expect(results.leakedPids).toEqual([]);
  expect(results.stdout).toContain("stress-ok-6");
});
