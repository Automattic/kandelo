import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";

const moduleUrl = `/@fs${fileURLToPath(new URL("./computer-library-reopened-browser.ts", import.meta.url))}`;

// The library closes when a computer begins to start. The start ends a moment
// after that computer runs, and by then the user can have opened it again.
for (const [what, reopen, closes] of [["closes the library that asked for it", false, 1], ["leaves a library alone that was opened since", true, 0]] as const) {
  test(`the end of a start ${what}`, async ({ page }) => {
    await page.goto("/terminate-atomics-test.html");
    await page.evaluate(async (url) => {
      const fixture = (await import(/* @vite-ignore */ url)).mountLibrary();
      Object.assign(window, { fixture, close: fixture.show() });
    }, moduleUrl);
    await page.getByRole("button", { name: "Open", exact: true }).click();
    if (reopen) await page.evaluate(() => { const w = window as any; w.close(); w.fixture.show(); });
    await expect(page.getByRole("button", { name: "Open", exact: true })).toHaveCount(1);
    expect(await page.evaluate(() => (window as any).fixture.endStart())).toBe(closes);
  });
}
