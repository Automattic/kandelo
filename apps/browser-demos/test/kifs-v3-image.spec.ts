/** A `/` image that is a KIFS v3 volume boots in the browser like an older one. */
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildKifsGuestFixture, capacityProgram, imageIdentity, kifsGuestPath, kifsGuestSuccess,
} from "../../../host/test/fixtures/kifs-v3-guest";
import { readSavedShellPrograms } from "../../../host/test/fixtures/kifs-v3-shell";
import { expect } from "../playwright-test";
import { opfsTest as test } from "./support/opfs-page";

const repository = resolve(import.meta.dirname, "../../..");

test("boots a KIFS v3 image from memory, from OPFS and as a saved computer, and exports its disk", async ({ page, baseURL }) => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-image-"));
  try {
    const fixture = buildKifsGuestFixture(directory, imageIdentity);
    const inputs = readSavedShellPrograms(capacityProgram);
    const imageUrl = new URL("/kifs-v3-image.kifs", baseURL).href;
    const kernelUrl = new URL("/kifs-v3-image-kernel.wasm", baseURL).href;
    const adapterUrl = new URL("/@fs/" + join(repository, "host/src/browser-kernel-host.ts"), baseURL).href;
    await page.route(imageUrl, route => route.fulfill({ body: fixture.image }));
    await page.route(kernelUrl, route => route.fulfill({ body: inputs.kernel }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const result = await page.evaluate(async ({ imageUrl, kernelUrl, adapterUrl, program, assets }) => {
      const { BrowserKernel } = await import(adapterUrl);
      const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
      const image = new Uint8Array(await (await fetch(imageUrl)).arrayBuffer());
      const closedLazyAssets = assets.map(asset => ({ ...asset, bytes: Uint8Array.from(asset.bytes) }));
      const text = (bytes: Uint8Array | null) => new TextDecoder().decode(bytes ?? undefined);
      type Init = (kernel: any) => Promise<void>;
      const boot = async <Result>(init: Init, use: (kernel: any, output: () => string) => Promise<Result>) => {
        let output = "";
        const record = (bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
        const kernel = new BrowserKernel({ memoryProfile: "constrained", onStdout: record, onStderr: record });
        try {
          await init(kernel);
          return await use(kernel, () => output);
        } finally {
          await kernel.destroy();
        }
      };
      const run = (init: Init) => boot(init, async (kernel, output) => {
        const { exit } = await kernel.spawnFromVfs(program, [program, "image"], { uid: 0, gid: 0 });
        return { status: await exit, output: output(), member: text(await kernel.readFileFromVfs("/opt/deferred/member")) };
      });
      const fromMemory: Init = kernel => kernel.initFromImage({ kernelWasm, vfsImage: image, closedLazyAssets });
      const root = await navigator.storage.getDirectory();
      const name = `kifs-v3-image-${crypto.randomUUID()}`;
      const file = await root.getFileHandle(name, { create: true });
      try {
        const writer = await file.createWritable();
        await writer.write(image);
        await writer.close();
        const boots = [
          await run(fromMemory),
          await run(kernel => kernel.initFromOpfsImage({ kernelWasm, vfsImageFile: file, closedLazyAssets })),
        ];
        // A saved computer keeps a disk made from the image, and its changes.
        const saved = (requireExisting: boolean): Init => kernel => kernel.initFromOpfsImage({
          kernelWasm, vfsImageFile: file, closedLazyAssets, persistentComputerName: name,
          experimentalResizablePersistenceName: name, requireExistingRootfsPersistence: requireExisting,
        });
        boots.push(await run(saved(false)));
        const kept = await boot(saved(true), async kernel => {
          await kernel.writeFileToVfs("/opt/kept", new Uint8Array([8]));
          return { format: kernel.getRootfsFormatVersion(), journal: kernel.getRootfsJournalEnabled() };
        });
        const keptBytes = await boot(saved(true),
          async kernel => Array.from(await kernel.readFileFromVfs("/opt/kept") ?? []));
        // An export needs a kernel with no process still shutting down.
        const vfsImage = await boot(fromMemory, async kernel => {
          await kernel.writeFileToVfs("/opt/captured", new Uint8Array([7]));
          return await kernel.exportRootfsImage() as Uint8Array;
        });
        const captured = await boot(
          kernel => kernel.initFromImage({ kernelWasm, vfsImage, closedLazyAssets }),
          async kernel => Array.from(await kernel.readFileFromVfs("/opt/captured") ?? []),
        );
        return { boots, captured, kept, keptBytes };
      } finally {
        await root.removeEntry(name);
      }
    }, { imageUrl, kernelUrl, adapterUrl, program: kifsGuestPath,
      assets: fixture.assets.map(asset => ({ ...asset, bytes: Array.from(asset.bytes) })) });
    for (const boot of result.boots) {
      expect(boot).toMatchObject({ status: 0, member: "deferred KIFS guest file\n" });
      expect(boot.output).toContain(kifsGuestSuccess);
    }
    expect(result.boots).toHaveLength(3);
    expect(result.captured).toEqual([7]);
    expect(result.kept).toEqual({ format: 3, journal: true });
    expect(result.keptBytes).toEqual([8]);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
