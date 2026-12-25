/** A new computer's disk, in real browser storage. */
import { resolve } from "node:path";
import { expect } from "../playwright-test";
import { opfsTest as test } from "./support/opfs-page";

const module = (name: string) => `/@fs/${resolve(import.meta.dirname, "../pages/kandelo/kernel-host", name)}`;
const urls = { disk: module("saved-disk.ts"), source: module("opfs-source-image.ts") };

test("the page's earlier record gives addresses only, and any damage to it gives none", async ({ page }) => {
  await page.goto("/trap-signal-test.html");
  const result = await page.evaluate(async urls => {
    const { recordedLazyAddresses } = await import(urls.disk);
    const parent = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay", { create: true });
    const name = `saved-disk-${crypto.randomUUID()}`;
    const assets = { deploymentBase: "/", directoryUrl: "https://assets.invalid/group/", manifestUrl: "https://assets.invalid/group/manifest.json" };
    const write = async (text: string) => {
      const writer = await (await parent.getFileHandle(`${name}.disk.json`, { create: true })).createWritable();
      await writer.write(text);
      await writer.close();
    };
    const read = async (text: string) => { await write(text); return recordedLazyAddresses(name); };
    const missing = await recordedLazyAddresses(name);
    try {
      return { assets, missing,
        whole: await read(JSON.stringify({ lazyAssets: assets, composition: { lazyUrlBase: "https://images.invalid/" } })),
        partly: await read(JSON.stringify({ lazyAssets: { ...assets, manifestUrl: 1 }, composition: { lazyUrlBase: "https://images.invalid/" } })),
        damaged: [await read(""), await read("{"), await read("null"), await read("[]")] };
    } finally { await parent.removeEntry(`${name}.disk.json`); }
  }, urls);
  expect(result.missing).toEqual({});
  expect(result.whole).toEqual({ urlBase: "https://images.invalid/", assets: result.assets });
  expect(result.partly).toEqual({ urlBase: "https://images.invalid/" });
  expect(result.damaged).toEqual([{}, {}, {}, {}]);
});

test("a downloaded KIFS v3 image becomes the disk without a copy, and an unfinished disk goes", async ({ page }) => {
  await page.goto("/trap-signal-test.html");
  const result = await page.evaluate(async urls => {
    const { hasDiskFiles, moveImageIntoDisk, removeUnfinishedDisk } = await import(urls.disk);
    const { stageRawVfsSourceImage } = await import(urls.source);
    const parent = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay", { create: true });
    const names = async () => (await Array.fromAsync(parent.keys())).sort();
    const stage = (bytes: Uint8Array<ArrayBuffer>) => stageRawVfsSourceImage(new Response(bytes), () => {});
    const image = new Uint8Array(200_000).fill(7);
    image.set(new TextEncoder().encode("KIFS"));
    const older = new Uint8Array(4096).fill(9);
    const id = crypto.randomUUID();
    const [name, sibling] = [`move-${id}`, `move-${id}-sibling`];

    const source = await stage(image);
    const before = await hasDiskFiles(name);
    const staged = (await names()).filter(file => file.startsWith("source-"));
    const moved = await moveImageIntoDisk(name, source);
    // The source has given its file away, so removing it is nothing to do.
    await source.remove();
    const afterMove = await names();
    const present = [before, await hasDiskFiles(name), await hasDiskFiles(sibling)];
    const disk = new Uint8Array(await (await (await parent.getFileHandle(`${name}.g0.volume`)).getFile()).arrayBuffer());

    const olderSource = await stage(older);
    const olderMoved = await moveImageIntoDisk(sibling, olderSource);
    const olderKept = (await olderSource.file.getFile()).size;
    await olderSource.remove();

    const unmovable = await stage(image);
    Object.defineProperty(unmovable.file, "move", { value: undefined });
    const unmovableError = await moveImageIntoDisk(sibling, unmovable).then(() => null, error => error.name);
    const unmovableKept = (await unmovable.file.getFile()).size;
    await unmovable.remove();

    for (const file of [`${name}.g0.volume-redo`, `${name}.g0.journal`, `${sibling}.g0.volume`]) {
      await parent.getFileHandle(file, { create: true });
    }
    await removeUnfinishedDisk(name);
    const afterCleanup = await names();
    await parent.removeEntry(`${sibling}.g0.volume`);
    return { name, sibling, present, staged: staged.length, moved, afterMove, same: disk.length === image.length && disk.every((byte, at) => byte === image[at]),
      olderMoved, olderKept, unmovableError, unmovableKept, afterCleanup };
  }, urls);
  expect(result.staged).toBe(1);
  expect(result.present).toEqual([false, true, false]);
  expect(result.moved).toBe(true);
  expect(result.afterMove).toEqual([`${result.name}.g0.volume`]);
  expect(result.same).toBe(true);
  expect(result).toMatchObject({ olderMoved: false, olderKept: 4096, unmovableError: "TypeError", unmovableKept: 200_000 });
  expect(result.afterCleanup).toEqual([`${result.sibling}.g0.volume`]);
});
