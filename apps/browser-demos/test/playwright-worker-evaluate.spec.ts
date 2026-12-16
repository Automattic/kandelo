// Whether Playwright can evaluate in a Worker that has not yet returned to its
// event loop, checked against the GPU-worker probe's `realmsInstrumented`.
//
// The probe evaluates in each kernel Worker as it appears, while that Worker
// is still running its first script. Playwright 1.66's Firefox 162 crashes
// the page's content process there, so the probe leaves Firefox
// uninstrumented. This spec fails when an engine's behavior and the probe's
// choice disagree: when a Playwright upgrade's Firefox answers, it asks for
// Firefox to be instrumented again, and when an engine starts crashing, it
// says so before the probe crashes the browser-memory gate. It uses no
// Kandelo code.
import { expect, test, type Browser } from "../playwright-test";
import { realmsInstrumented } from "./support/gpu-worker-probe";

const PAGE = "/__playwright-worker-evaluate.html";
// The busy Worker runs its first script for 5 s without yielding.
const BUSY = "const end = Date.now() + 5000; while (Date.now() < end) {}";
const IDLE = "setInterval(() => {}, 1000);";

type Outcome = "answered" | "crashed" | "no answer" | `unexpected ${string}`;

/** Creates one Worker in a fresh context and evaluates `1` in it as soon as
 * Playwright reports it. */
async function evaluateOnArrival(browser: Browser, source: string): Promise<Outcome> {
  const context = await browser.newContext();
  try {
    const page = await context.newPage();
    await page.route(`**${PAGE}`, (route) =>
      route.fulfill({ contentType: "text/html", body: "<!doctype html><title>worker evaluate</title>" }));
    await page.goto(PAGE);
    const outcome = new Promise<Outcome>((resolve) => {
      page.on("crash", () => resolve("crashed"));
      page.on("worker", (worker) => worker.evaluate("1").then(
        (value) => resolve(value === 1 ? "answered" : `unexpected ${String(value)}`),
        () => {}, // A crash is reported by the page's crash event.
      ));
      setTimeout(() => resolve("no answer"), 15_000);
    });
    await page.evaluate((script) => {
      const url = URL.createObjectURL(new Blob([script], { type: "text/javascript" }));
      (window as unknown as { probeWorker: Worker }).probeWorker = new Worker(url);
    }, source);
    return await outcome;
  } finally {
    await Promise.race([context.close().catch(() => {}), new Promise((resolve) => setTimeout(resolve, 3_000))]);
  }
}

test("evaluating in a Worker before it yields matches the GPU-worker probe", async ({ browser, browserName }) => {
  test.setTimeout(60_000);
  expect(await evaluateOnArrival(browser, IDLE), "an idle Worker must answer").toBe("answered");
  const busy = await evaluateOnArrival(browser, BUSY);
  const instrumented = realmsInstrumented(browserName);
  expect(busy, instrumented
    ? `Playwright's ${browserName} no longer answers a Worker that has not yielded; make realmsInstrumented false for it in gpu-worker-probe.ts`
    : `Playwright's ${browserName} now answers a Worker that has not yielded; make realmsInstrumented true for it and remove the ${browserName} notes in gpu-worker-probe.ts and docs/architecture.md`,
  ).toBe(instrumented ? "answered" : "crashed");
});
