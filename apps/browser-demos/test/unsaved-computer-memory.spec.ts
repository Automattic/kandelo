import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import {
  deletedFilesMemoryFixture, deletedFilesMemoryPath, deletedFilesMemorySuccess,
} from "../../../host/test/fixtures/deleted-files-memory";
import { expect, test } from "../playwright-test";

test("keeps open and mapped files while the memory of deleted ones is gathered", async ({ page, baseURL }) => {
  test.setTimeout(180_000);
  const { image, program } = await deletedFilesMemoryFixture();
  const at = (path: string) => new URL(path, baseURL).href;
  const files = { image, program, kernel: readFileSync(resolveBinary("kernel.wasm")) };
  for (const [name, bytes] of Object.entries(files)) {
    await page.route(at(`/__deleted_files_${name}`), route => route.fulfill({ body: Buffer.from(bytes) }));
  }
  await page.goto(at("/trap-signal-test.html"));
  const result = await page.evaluate(async ({ moduleUrl, path }) => {
    const { BrowserComputer } = await import(moduleUrl);
    const get = async (name: string) => (await fetch(`/__deleted_files_${name}`)).arrayBuffer();
    let output = "";
    const add = (bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
    const kernel = new BrowserComputer({ onStdout: (_pid: number, data: Uint8Array) => add(data), onStderr: (_pid: number, data: Uint8Array) => add(data) });
    try {
      await kernel.start({ from: new Uint8Array(await get("image")), kernel: await get("kernel") });
      return { code: await (await kernel.spawn(await get("program"), [path])).exit, output };
    } finally {
      await kernel.destroy();
    }
  }, { moduleUrl: at(`/@fs/${resolve(import.meta.dirname, "../../../host/src/owner/browser/computer.ts")}`), path: deletedFilesMemoryPath });
  expect(result.output).toContain(deletedFilesMemorySuccess);
  expect(result.code).toBe(0);
});
