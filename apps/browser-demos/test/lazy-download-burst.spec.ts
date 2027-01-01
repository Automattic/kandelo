import { expect, test } from "../playwright-test";

// A fast server hands over whole archives at once, so the kernel's reports of
// many percents wait in the page's queue and arrive one right after the other.
test("a burst of download reports draws the notice without nested updates", async ({ page }) => {
  const errors: string[] = [];
  page.on("console", message => { if (/update depth/i.test(message.text())) errors.push(message.text()); });
  await page.goto("/terminate-atomics-test.html");
  await page.evaluate(async moduleUrl => {
    const { ActiveComputer, mountLazyDownloadToasts } = await import(/* @vite-ignore */ moduleUrl);
    const host = new ActiveComputer();
    mountLazyDownloadToasts(host);
    const reports = new MessageChannel();
    await new Promise<void>(done => {
      reports.port2.onmessage = ({ data }) => {
        host.emitLazyDownloadEvent(data);
        if (data.status === "complete") done();
      };
      for (let id = 0; id < 4; id++) for (let percent = 0; percent <= 100; percent++) {
        reports.port1.postMessage({
          id: `archive-${id}`, kind: "tree", mountPrefix: "/", url: `https://example.test/${id}.tar.zst`,
          status: percent === 0 ? "started" : percent === 100 && id === 3 ? "complete" : "progress",
          loadedBytes: percent, totalBytes: 100, t: id * 101 + percent,
        });
      }
    });
  }, "/test/lazy-download-summary-browser.ts");
  await expect(page.locator(".kdownload-toast", { hasText: "OK" })).toHaveCount(1);
  expect(errors).toEqual([]);
});
