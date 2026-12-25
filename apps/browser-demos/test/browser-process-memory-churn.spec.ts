import { expect, test } from "../playwright-test";

// A build starts and ends hundreds of processes a second. On WebKit the
// fixture leaves only an iOS-sized slice of the reservation pool free, so
// retired but uncollected memories make the engine refuse new ones. The
// browser host must still give every process its memory: the factory
// retries a refusal in the owner realm, and the allocator waits for
// collection and retries when that fails too. Other engines run the same
// churn as a parity check.
test("process memory churn near the engine's limit never fails a process", async ({ page }) => {
  test.setTimeout(120_000);
  await page.goto("/trap-signal-test.html");
  const result = await page.evaluate(async () => {
    const worker = new Worker(new URL(
      "/test/fixtures/browser-process-memory-churn-worker.ts", location.href,
    ), { type: "module" });
    try {
      return await new Promise<Record<string, unknown>>((resolve, reject) => {
        worker.onmessage = event => resolve(event.data);
        worker.onerror = event => reject(new Error(event.message));
        worker.postMessage("churn");
      });
    } finally {
      worker.terminate();
    }
  });
  test.info().annotations.push({ type: "churn", description: JSON.stringify(result) });
  expect(result.error).toBeUndefined();
  expect(result.failures).toEqual([]);
  expect(result.finished).toBe(600);
  if (result.chargesDeclaredCeilings) {
    // Without refusals in the disposable realm the fixture did not reach
    // the pool limit, and the test would not exercise recovery.
    expect(result.ownerRealmConstructions).toBeGreaterThan(0);
  }
});
