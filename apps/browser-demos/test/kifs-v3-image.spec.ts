/** A `/` image boots in the browser, and becomes the disk of a saved computer. */
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildKifsGuestFixture, capacityProgram, kifsGuestPath, kifsGuestProgram, kifsGuestSuccess,
} from "../../../host/test/fixtures/kifs-v3-guest";
import { readSavedShellPrograms } from "../../../host/test/fixtures/kifs-v3-shell";
import { expect } from "../playwright-test";
import { imageActivationRecord } from "./support/image-activation-record";
import { opfsTest as test } from "./support/opfs-page";

const repository = resolve(import.meta.dirname, "../../..");

test("boots a KIFS v3 image from memory, from OPFS and as a saved computer, and exports its disk", async ({ page, baseURL }) => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-image-"));
  try {
    const fixture = buildKifsGuestFixture(directory);
    const inputs = readSavedShellPrograms(capacityProgram);
    const imageUrl = new URL("/kifs-v3-image.kifs", baseURL).href;
    const kernelUrl = new URL("/kifs-v3-image-kernel.wasm", baseURL).href;
    const adapterUrl = new URL("/@fs/" + join(repository, "host/src/owner/browser/computer.ts"), baseURL).href;
    await page.route(imageUrl, route => route.fulfill({ body: fixture.image }));
    await page.route(kernelUrl, route => route.fulfill({ body: inputs.kernel }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const result = await page.evaluate(async ({ imageUrl, kernelUrl, adapterUrl, program, assets }) => {
      const { BrowserComputer, internals } = await import(adapterUrl);
      const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
      const image = new Uint8Array(await (await fetch(imageUrl)).arrayBuffer());
      const closedLazyAssets = assets.map(asset => ({ ...asset, bytes: Uint8Array.from(asset.bytes) }));
      const text = (bytes: Uint8Array | null) => new TextDecoder().decode(bytes ?? undefined);
      type Init = (kernel: any) => Promise<void>;
      const boot = async <Result>(init: Init, use: (kernel: any, output: () => string) => Promise<Result>) => {
        let output = "";
        const record = (bytes: Uint8Array) => { output += new TextDecoder().decode(bytes); };
        const kernel = new BrowserComputer({ onStdout: (_pid: number, data: Uint8Array) => record(data), onStderr: (_pid: number, data: Uint8Array) => record(data) }, { memoryProfile: "constrained" });
        try {
          await init(kernel);
          return await use(kernel, () => output);
        } finally {
          await kernel.destroy();
        }
      };
      const run = (init: Init) => boot(init, async (kernel, output) => {
        const { exit } = await kernel.spawn(program, [program, "image"], { uid: 0, gid: 0 });
        return { status: await exit, output: output(), member: text(await kernel.readFileFromVfs("/opt/deferred/member")) };
      });
      const fromMemory: Init = kernel => internals(kernel).start({ from: image, kernel: kernelWasm, lazyFiles: { closedAssets: closedLazyAssets } });
      const root = await navigator.storage.getDirectory();
      const name = `kifs-v3-image-${crypto.randomUUID()}`;
      const file = await root.getFileHandle(name, { create: true });
      try {
        const writer = await file.createWritable();
        await writer.write(image);
        await writer.close();
        const boots = [
          await run(fromMemory),
          await run(kernel => internals(kernel).start({ from: { file }, kernel: kernelWasm, lazyFiles: { closedAssets: closedLazyAssets } })),
        ];
        // A saved computer keeps a disk made from the image, and its changes.
        const saved = (requireExisting: boolean): Init => kernel => internals(kernel).start({
          from: { file },
          kernel: kernelWasm,
          lazyFiles: { closedAssets: closedLazyAssets },
          savedComputer: { name, mustExist: requireExisting },
        });
        boots.push(await run(saved(false)));
        const kept = await boot(saved(true), async kernel => {
          await kernel.writeFileToVfs("/opt/kept", new Uint8Array([8]));
          return { format: internals(kernel).getRootfsFormatVersion(), journal: internals(kernel).getRootfsJournalEnabled() };
        });
        const keptBytes = await boot(saved(true),
          async kernel => Array.from(await kernel.readFileFromVfs("/opt/kept") ?? []));
        // An export needs a kernel with no process still shutting down.
        const vfsImage = await boot(fromMemory, async kernel => {
          await kernel.writeFileToVfs("/opt/captured", new Uint8Array([7]));
          return await internals(kernel).exportRootfsImage() as Uint8Array;
        });
        const captured = await boot(
          kernel => internals(kernel).start({ from: vfsImage, kernel: kernelWasm, lazyFiles: { closedAssets: closedLazyAssets } }),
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

/** The Library's way: the disk is the download itself. */
test("makes a new computer's disk of its image, and opens it without the image", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-disk-"));
  try {
    const fixture = buildKifsGuestFixture(directory);
    const bodies: Record<string, Buffer> = {
      "/kifs-v3-disk.kifs": fixture.image,
      "/kifs-v3-disk-kernel.wasm": Buffer.from(readSavedShellPrograms(capacityProgram).kernel),
    };
    for (const [path, body] of Object.entries(bodies)) {
      await page.route(new URL(path, baseURL).href, route => route.fulfill({ body }));
    }
    const adapterUrl = new URL("/@fs/" + join(repository, "host/src/owner/browser/computer.ts"), baseURL).href;
    const programAt = fixture.image.indexOf(readFileSync(kifsGuestProgram).subarray(0, 4096));
    expect(programAt).toBeGreaterThan(0);
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const result = await page.evaluate(async ({ adapterUrl, program, programAt, assets, imageRecord }) => {
      const { BrowserComputer, PreparedKernelWorkers, internals } = await import(adapterUrl);
      const bytes = async (path: string) => new Uint8Array(await (await fetch(path)).arrayBuffer());
      const kernelWasm = (await bytes("/kifs-v3-disk-kernel.wasm")).buffer;
      const image = await bytes("/kifs-v3-disk.kifs");
      const sha256 = async (content: Uint8Array<ArrayBuffer>) =>
        [...new Uint8Array(await crypto.subtle.digest("SHA-256", content))].map(byte => byte.toString(16).padStart(2, "0")).join("");
      const closedLazyAssets = assets.map(asset => ({ ...asset, bytes: Uint8Array.from(asset.bytes) }));
      const text = (content: Uint8Array | null) => new TextDecoder().decode(content ?? undefined);
      const parent = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay", { create: true });
      const names = () => Array.fromAsync(parent.keys());
      const place = async (name: string, content: Uint8Array<ArrayBuffer>) => {
        const file = await parent.getFileHandle(name, { create: true });
        const writer = await file.createWritable();
        await writer.write(content);
        await writer.close();
        return file;
      };
      const boot = async <Result>(init: (kernel: any) => Promise<void>, use: (kernel: any) => Promise<Result>) => {
        const kernel = new BrowserComputer({}, { memoryProfile: "constrained", preparedWorkers: new PreparedKernelWorkers() });
        try {
          await init(kernel);
          return await use(kernel);
        } finally { await kernel.destroy(); }
      };
      const failure = (init: (kernel: any) => Promise<void>) => boot(init, async () => "started").catch(error => String(error));
      const start = (name: string, installImageSha256?: string) => (kernel: any) => internals(kernel).start({
        from: installImageSha256 === undefined ? "disk" : { downloadedDisk: installImageSha256 },
        kernel: kernelWasm,
        lazyFiles: { closedAssets: closedLazyAssets },
        savedComputer: { name },
      });
      const digests = { image: await sha256(image) };
      const prefix = `kifs-v3-disk-${crypto.randomUUID()}`;
      const first = async (kernel: any) => {
        const { exit } = await kernel.spawn(program, [program, "image"], { uid: 0, gid: 0 });
        const status = await exit;
        await kernel.writeFileToVfs("/opt/kept", new Uint8Array([8]));
        await internals(kernel).prepareVfsDirectory("/srv/data/private", 0o750, 1000, 1001);
        return { status, format: internals(kernel).getRootfsFormatVersion(), journal: internals(kernel).getRootfsJournalEnabled() };
      };
      const second = async (kernel: any) => ({
        kept: Array.from(await kernel.readFileFromVfs("/opt/kept") ?? []),
        member: text(await kernel.readFileFromVfs("/opt/deferred/member")),
        owned: await internals(kernel).statVfsPath("/srv/data/private"),
      });
      try {
        // The download itself.
        const inPlace = `${prefix}-v3`;
        await place(`${inPlace}.g0.volume`, image);
        const installed = [await boot(start(inPlace, digests.image), first)];
        const reopened = [await boot(start(inPlace), second)];
        const again = await failure(start(inPlace, digests.image));
        const afterRefusals = await boot(start(inPlace), second);

        // A disk made from a file beside it needs that file no more.
        const copied = `${prefix}-copied`;
        const source = await place(`${copied}.vfs`, image);
        installed.push(await boot(async kernel => {
          await internals(kernel).start({
            from: { file: source },
            kernel: kernelWasm,
            lazyFiles: { closedAssets: closedLazyAssets },
            savedComputer: { name: copied },
          });
          await parent.removeEntry(`${copied}.vfs`);
        }, first));
        reopened.push(await boot(start(copied), second));

        // The kernel tells a disk that no install finished from a damaged one.
        const copy = async (from: string, to: string, kinds: string[]) => {
          for (const kind of kinds) {
            await place(`${to}.${kind}`, new Uint8Array(await (await (await parent.getFileHandle(`${from}.${kind}`)).getFile()).arrayBuffer()));
          }
        };
        const stopped = `${prefix}-stopped`;
        const unfinished = [await failure(start(`${prefix}-absent`))];
        await place(`${stopped}.g0.volume`, image);
        unfinished.push(await failure(start(stopped)));
        // The install's first record names the image, and no disk yet.
        for (const control of ["activation0", "activation1"]) await place(`${stopped}.${control}`, new Uint8Array(imageRecord));
        unfinished.push(await failure(start(stopped)));
        await copy(inPlace, stopped, ["g0.volume", "g0.volume-redo", "g0.volume-seal"]);
        unfinished.push(await failure(start(stopped)));
        for (const control of ["activation0", "activation1"]) await parent.removeEntry(`${stopped}.${control}`);
        const lostControls = await failure(start(stopped));
        const noDownload = await failure(start(`${prefix}-absent`, digests.image));
        const damaged = `${prefix}-damaged`;
        const bad = image.slice();
        bad[programAt + 100] ^= 1;
        await place(`${damaged}.g0.volume`, bad);
        const damage = await boot(start(damaged, await sha256(bad)), async kernel => ({
          program: await kernel.readFileFromVfs(program).then(() => "read", (error: unknown) => String(error)),
          member: text(await kernel.readFileFromVfs("/opt/deferred/member")),
        }));
        return { installed, reopened, again, afterRefusals, unfinished, lostControls, noDownload, damage };
      } finally {
        for (const name of await names()) if (name.startsWith(prefix)) await parent.removeEntry(name).catch(() => {});
      }
    }, { adapterUrl, program: kifsGuestPath, programAt,
      imageRecord: Array.from(imageActivationRecord(createHash("sha256").update(fixture.image).digest())),
      assets: fixture.assets.map(asset => ({ ...asset, bytes: Array.from(asset.bytes) })) });
    const files = { kept: [8], member: "deferred KIFS guest file\n", owned: { mode: 0o40750, uid: 1000, gid: 1001 } };
    for (const first of result.installed) expect(first).toEqual({ status: 0, format: 3, journal: true });
    for (const second of [...result.reopened, result.afterRefusals]) expect(second).toMatchObject(files);
    expect(result.installed).toHaveLength(2);
    expect(result.unfinished).toEqual(Array(4).fill("UnfinishedDiskError: This computer's disk was never finished"));
    for (const refused of [result.again, result.lostControls]) expect(refused).toMatch(/generation/i);
    expect(result.noDownload).toContain("missing from the computer's storage");
    // The disk starts, and only a read of the damaged file fails.
    expect(result.damage).toEqual({ program: expect.stringContaining("errno 5"), member: files.member });
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
