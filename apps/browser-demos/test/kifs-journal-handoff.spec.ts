import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { stagePartialShell } from "../../../host/test/fixtures/kifs-v3-shell";
import { expect } from "../playwright-test";
import { opfsTest as test } from "./support/opfs-page";

test.skip(!process.env.KANDELO_KIFS_BENCH_KERNEL, "requires the freshly packaged KIFS journal kernel and shell");

test("rotates a live journal twice over OPFS and reopens the selected pair", async ({ page, baseURL }, testInfo) => {
  test.setTimeout(120_000);
  const directory = mkdtempSync(join(tmpdir(), "kifs-journal-handoff-"));
  try {
    const stage = stagePartialShell(directory, "journaled");
    const file = (path: string) => new URL(path, baseURL).href;
    const imageUrl = file("/kifs-journal-handoff-image");
    const kernelUrl = file("/kifs-journal-handoff-kernel");
    await page.route(imageUrl, route => route.fulfill({ body: readFileSync(stage.path) }));
    await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(process.env.KANDELO_KIFS_BENCH_KERNEL!) }));
    await page.goto(file("/trap-signal-test.html"));
    const result = await page.evaluate(async ({ imageUrl, kernelUrl, identity }) => {
      const [image, kernel] = await Promise.all([imageUrl, kernelUrl].map(async url => (await fetch(url)).arrayBuffer()));
      const worker = new Worker("/test/fixtures/kifs-journal-handoff-worker.ts", { type: "module" });
      try {
        return await new Promise<{ handoffs: { journalBytesBefore: number; journalBytesAfter: number }[]; recoveredBytes: number }>((resolve, reject) => {
          worker.onmessage = ({ data }) => data.error ? reject(new Error(data.error)) : resolve(data);
          worker.onerror = event => reject(new Error(event.message));
          worker.postMessage({ image, kernel, identity }, [image, kernel]);
        });
      } finally { worker.terminate(); }
    }, { imageUrl, kernelUrl, identity: stage.identity });
    expect(result.handoffs).toHaveLength(2);
    for (const handoff of result.handoffs) {
      expect(handoff.journalBytesBefore).toBeGreaterThan(3 * 1024 * 1024);
      expect(handoff.journalBytesAfter).toBe(8192);
    }
    expect(result.recoveredBytes).toBe(224 * 1024);
    console.log("KIFS journal handoff " + JSON.stringify({ host: testInfo.project.name, ...result }));
  } finally { rmSync(directory, { force: true, recursive: true }); }
});
