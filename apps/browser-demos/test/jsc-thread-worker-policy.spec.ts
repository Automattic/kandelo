import { expect, test } from "../playwright-test";
import { resolve } from "node:path";

// [RUNTIME-WORKAROUND: JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN]
// Browser workers choose how they end from their own user agent: on
// JavaScriptCore a Worker has its instances collected before it may end;
// elsewhere it is terminated at once. Check that each
// engine's real user agent, in the page and in a Worker, selects its policy,
// so a detection change cannot silently move WebKit back onto the path that
// crashes it, or other engines onto the workaround.
test("each engine selects how its Workers end from its own user agent", async ({
  browserName,
  page,
  baseURL,
}) => {
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const selected = await page.evaluate(async (moduleUrl) => {
    const { isJavaScriptCoreUserAgent } = await import(/* @vite-ignore */ moduleUrl);
    const worker = new Worker(URL.createObjectURL(new Blob(
      ["postMessage(navigator.userAgent)"],
      { type: "text/javascript" },
    )));
    const workerUserAgent = await new Promise<string>((done) => {
      worker.onmessage = ({ data }) => done(data as string);
    });
    worker.terminate();
    return {
      page: isJavaScriptCoreUserAgent(navigator.userAgent) as boolean,
      worker: isJavaScriptCoreUserAgent(workerUserAgent) as boolean,
    };
  }, new URL(
    `/@fs/${resolve(import.meta.dirname, "../../../host/src/shared/runtime-memory-profile.ts")}`,
    baseURL,
  ).href);
  const javaScriptCore = browserName === "webkit";
  expect(selected).toEqual({ page: javaScriptCore, worker: javaScriptCore });
});
