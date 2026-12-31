import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, test } from "../playwright-test";
import { buildProgramsFixture, requireBuiltFixtures } from "./support/program-fixtures";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { groupedFixture, writeGroupedFixtureVariant } from "../../../host/test/support/grouped-fixture";

// The dedicated Node worker exercises the same guest probe.
// Exercise the browser's real exec path, not a mocked resource transition.
test.use({ serviceWorkers: "block" });

test("cursor buffers retain their pixels across browser guest exec", async ({ page, baseURL }) => {
  const cursor = buildProgramsFixture("test-fixtures/wasm32/kms-cursor.wasm");
  requireBuiltFixtures([cursor]);
  const ordinary = readFileSync(cursor);
  const image = KandeloImageFs.create();
  let imageBytes: Uint8Array;
  try {
    image.mkdir("/bin", 0o755);
    image.writeFile("/bin/kms-cursor", ordinary, 0o755);
    // Both spawn and exec resolve the VFS variant associated with the ordinary file.
    writeGroupedFixtureVariant(image, ordinary, groupedFixture(ordinary));
    imageBytes = await image.saveImage();
  } finally {
    image.reset();
  }
  const kernelUrl = new URL("/__cursor_exec_kernel.wasm", baseURL).href;
  const imageUrl = new URL("/__cursor_exec_image.vfs", baseURL).href;
  await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(imageBytes) }));
  // Use an inert COI-served document: this probe supplies its own kernel
  // and image and must not activate the test runner's unrelated boot assets.
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const modulePath = fileURLToPath(new URL("../../../host/src/owner/browser/computer.ts", import.meta.url));
  const result = await page.evaluate(async ({ moduleUrl, kernelUrl, imageUrl }) => {
    const { BrowserComputer, internals } = await import(moduleUrl);
    let stdout = "", stderr = "";
    const kernel = new BrowserComputer({
      onStdout: (_pid: number, bytes: Uint8Array) => { stdout += new TextDecoder().decode(bytes); },
      onStderr: (_pid: number, bytes: Uint8Array) => { stderr += new TextDecoder().decode(bytes); },
    });
    try {
      await kernel.start({
        from: new Uint8Array(await (await fetch(imageUrl)).arrayBuffer()),
        kernel: await (await fetch(kernelUrl)).arrayBuffer(),
      });
      const child = await internals(kernel).spawn("/bin/kms-cursor", ["kms-cursor", "exec"],
        { uid: 1000, gid: 1000, groups: [23, 44], memoryGroup: { create: { memoryBytes: 2048 * 65536, gpu: true } } });
      return { exitCode: await child.exit, stdout, stderr };
    } finally { await kernel.destroy(); }
  }, { moduleUrl: new URL(`/@fs/${modulePath}`, baseURL).href, kernelUrl, imageUrl });
  expect(result.exitCode, result.stderr + result.stdout).toBe(0);
  expect(result.stdout).toContain("kms-cursor-exec: ok");
});
