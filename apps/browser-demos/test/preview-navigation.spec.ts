import { expect, test } from "../playwright-test";
import { gotoInPreview } from "./support/kandelo-computer";

for (const { title, options } of [
  { title: "preview navigation waits for the destination document to commit", options: undefined },
  { title: "preview document navigation waits for the destination to commit", options: { initiator: "document" } },
] as const) {
  test(title, async ({ page, baseURL }) => {
    const origin = new URL("/navigation-contract/", baseURL);
    const source = new URL("source.html", origin).href;
    const destination = new URL("destination.html", origin).href;
    const responseGate = Promise.withResolvers<void>();
    const requestObserved = Promise.withResolvers<void>();
    await page.route(new URL("host.html", origin).href, route => route.fulfill({
      contentType: "text/html",
      body: '<iframe title="navigation target" src="source.html"></iframe>',
    }));
    await page.route(source, route => route.fulfill({
      contentType: "text/html", body: "<body>Original document</body>",
    }));
    await page.route(destination, async route => {
      requestObserved.resolve();
      await responseGate.promise;
      await route.fulfill({ contentType: "text/html", body: '<form id="destination-form">Destination document</form>' });
    });
    await page.goto(new URL("host.html", origin).href);
    const frame = page.frameLocator('iframe[title="navigation target"]');
    await expect(frame.locator("body")).toContainText("Original document");

    let navigationResolved = false;
    const navigation = gotoInPreview(frame, origin.pathname, "destination.html", options)
      .then(() => { navigationResolved = true; });
    try {
      await requestObserved.promise;
      await page.evaluate(() => document.readyState);
      expect(navigationResolved).toBe(false);
    } finally {
      responseGate.resolve();
      await navigation;
    }
    await expect(frame.locator("#destination-form")).toBeVisible();
    expect(page.frames().some(child => child.url() === destination)).toBe(true);
  });
}
