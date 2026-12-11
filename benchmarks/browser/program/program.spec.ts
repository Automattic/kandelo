import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "../../../apps/browser-demos/playwright-test";
import { programOrder, type ProgramRun } from "../../program-sample";

test.use({ silentAudio: true });
const out = process.env.KANDELO_PROGRAM_PERF_OUT!;
const run = JSON.parse(readFileSync(join(out, "run.json"), "utf8")) as ProgramRun & {
  browserRuntime: "chromium" | "firefox" | "webkit";
};
test.use({ browserName: run.browserRuntime });

test("measure the portable guest command", async ({ page, browser }) => {
  test.setTimeout(60_000 + 3 * run.workload.timeoutMs * run.rounds * run.variants.length);
  page.on("console", message => {
    if (message.type() === "warning" || message.type() === "error") {
      appendFileSync(join(out, "browser-diagnostics.log"), `${message.type()}: ${message.text()}\n`);
    }
  });
  page.on("pageerror", error => {
    appendFileSync(join(out, "browser-diagnostics.log"), `${error.stack ?? error.message}\n`);
  });
  await page.goto("/");
  expect(await page.evaluate(() => crossOriginIsolated)).toBe(true);
  await page.evaluate(count => window.prepareProgramBenchmark(count), run.variants.length);
  writeFileSync(join(out, "runtime.json"), JSON.stringify({ version: browser.version() }));
  for (let round = 0; round < run.rounds; round++) {
    for (const variant of programOrder(run.variants, round)) {
      const sample = await page.evaluate(args => window.runProgramBenchmark(...args),
        [round, run.variants.indexOf(variant), variant, run.workload] as const);
      appendFileSync(join(out, "samples.jsonl"), JSON.stringify(sample) + "\n");
      expect(sample.failure, sample.stderr).toBeUndefined();
    }
  }
});
