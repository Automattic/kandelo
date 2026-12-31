import { expect, test } from "../playwright-test";
import { fileURLToPath } from "node:url";
import { crashSource, engineCrashes } from "../../../host/test/support/engine-crashes";

// Kandelo knows a crash only by the words of the engine, and engines change
// them. So this crashes for real, in a Worker as programs do, and gives the
// text to the classifier that browsers get. A new browser that fails here
// needs its text in host/src/program/trap-signals.ts.
test("@trap-signal knows every crash of this engine", async ({ page, baseURL }) => {
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const module = fileURLToPath(new URL("../../../host/src/program/trap-signals.ts", import.meta.url));
  const seen = await page.evaluate(async ({ url, source, crashes }) => {
    const { classifyWasmCrashSignal } = await import(/* @vite-ignore */ url);
    const script = URL.createObjectURL(new Blob([
      `${source}; onmessage = ({ data }) => postMessage(data.map(crash));`,
    ], { type: "text/javascript" }));
    const worker = new Worker(script);
    try {
      const errors = await new Promise<Error[]>((resolve, reject) => {
        worker.onmessage = ({ data }) => resolve(data);
        worker.onerror = (event) => reject(new Error(event.message));
        worker.postMessage(crashes.map(({ module }) => module));
      });
      return errors.map((error, at) => ({
        name: crashes[at]!.name, message: error.message, signal: classifyWasmCrashSignal(error)?.signum ?? null,
      }));
    } finally {
      worker.terminate();
      URL.revokeObjectURL(script);
    }
  }, { url: new URL(`/@fs${module}`, baseURL).href, source: crashSource, crashes: engineCrashes });
  expect(seen).toEqual(engineCrashes.map(({ name, signal }) => ({ name, message: expect.any(String), signal })));
});
