// A program linked with `-fkandelo-signal-polls` gets signals while it
// computes. Node runs the same cases in host/test/signal-polls.test.ts.
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { expect, test } from "../playwright-test";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { CASES, LAYOUTS } from "../../../host/test/support/signal-polls";
import { signalPollsImage } from "../../../host/test/support/signal-polls-image";

const root = resolve(import.meta.dirname, "../../..");
let directory: string;

test.beforeAll(async () => {
  test.setTimeout(120_000);
  mkdirSync(join(root, ".scratch"), { recursive: true });
  directory = mkdtempSync(join(root, ".scratch/signal-polls-"));
  writeFileSync(join(directory, "index.html"), "<!doctype html><title>Signal polls</title>");
  writeFileSync(join(directory, "kernel.wasm"), readFileSync(resolveBinary("kernel.wasm")));
  writeFileSync(join(directory, "programs.vfs"), await signalPollsImage());
});
test.afterAll(() => { if (directory) rmSync(directory, { recursive: true, force: true }); });

for (const layout of LAYOUTS) {
  test(`signals while a program computes (${layout})`, async ({ page }) => {
    test.setTimeout(90_000);
    await page.goto(`/@fs${directory}/index.html`);
    const { runs, diagnostics } = await page.evaluate(async ({ root, directory, layout }) => {
      const { BrowserComputer, internals } = await import(`/@fs${root}/host/src/owner/browser/computer.ts`);
      const { CASES, Cases } = await import(`/@fs${root}/host/test/support/signal-polls.ts`);
      const load = async (name: string) => (await fetch(`/@fs${directory}/${name}`)).arrayBuffer();
      const cases = new Cases(), diagnostics: unknown[] = [], runs: Record<string, unknown> = {};
      const host = new BrowserComputer({
        onStdout: cases.onOutput, onStderr: cases.onOutput,
        onHostDiagnostic: (event: unknown) => diagnostics.push(event),
      }, { onPtyOutput: cases.onPtyOutput });
      try {
        await internals(host).start({ from: await load("programs.vfs"), kernel: await load("kernel.wasm"), transferImage: true });
        for (const name of CASES) {
          // A signal that does not come would keep the page here for ever.
          const late = new Promise((resolve) => setTimeout(resolve, 20_000, "no end"));
          const run = await Promise.race([cases.run(internals(host), layout, name), late]);
          runs[name] = run;
          if (run === "no end") break;
        }
        return { runs, diagnostics };
      } finally {
        await host.destroy();
      }
    }, { root, directory, layout });
    for (const name of CASES) {
      expect(runs[name], `${name}: ${JSON.stringify(diagnostics)}`)
        .toMatchObject({ status: 0, output: expect.stringContaining(`PASS ${name}`) });
    }
    expect(diagnostics).toEqual([]);
  });
}
