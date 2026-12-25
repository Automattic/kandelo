/** The record that finishes a new computer's disk, in real browser storage. */
import { resolve } from "node:path";
import { expect } from "../playwright-test";
import { opfsTest as test } from "./support/opfs-page";

const module = (name: string) => `/@fs/${resolve(import.meta.dirname, "../pages/kandelo/kernel-host", name)}`;
const urls = { disk: module("saved-disk.ts"), source: module("opfs-source-image.ts") };

test("a computer's disk record is whole, its own, or an error", async ({ page }) => {
  await page.goto("/trap-signal-test.html");
  const result = await page.evaluate(async urls => {
    const { loadSavedDisk, saveSavedDisk } = await import(urls.disk);
    const parent = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay", { create: true });
    const name = `saved-disk-${crypto.randomUUID()}`;
    const disk = {
      imageSha256: "ab".repeat(32),
      composition: {
        imageConfig: { version: 1, defaultProfile: "shell", profiles: { shell: {} } }, profileId: "shell",
        terminalSession: null, requiredServices: ["init"], lazyUrlBase: "https://images.invalid/",
      },
    };
    const load = (identity = "one") => loadSavedDisk(name, identity)
      .then((value: unknown) => ({ value }), (error: Error) => ({ error: error.message }));
    const file = () => parent.getFileHandle(`${name}.disk.json`, { create: true });
    const read = async () => (await (await file()).getFile()).text();
    const write = async (text: string) => {
      const writer = await (await file()).createWritable();
      await writer.write(text);
      await writer.close();
    };
    try {
      const missing = [await load()];
      await file();
      missing.push(await load());
      await saveSavedDisk(name, "one", disk);
      const saved = await load();
      const other = await load("two");
      const text = await read();
      const damaged: Record<string, unknown> = {};
      const change = async (label: string, edit: (record: any) => void) => {
        const record = JSON.parse(text);
        edit(record);
        await write(JSON.stringify(record));
        damaged[label] = await load();
      };
      for (const length of [1, text.length - 1]) {
        await write(text.slice(0, length));
        damaged[`cut to ${length}`] = await load();
      }
      await change("image", record => { record.imageSha256 = "cd".repeat(32); });
      await change("profile", record => { record.composition.profileId = "other"; });
      await change("identity", record => { record.identity = "two"; });
      await change("no digest", record => { delete record.sha256; });
      await change("no composition", record => { delete record.composition; });
      await write("null");
      damaged.null = await load();
      await change("later format", record => { record.format = "kandelo-computer-disk-v2"; });
      const later = damaged["later format"];
      delete damaged["later format"];
      await write(text);
      return { disk, missing, saved, other, damaged, later, again: await load() };
    } finally { await parent.removeEntry(`${name}.disk.json`); }
  }, urls);
  // The file is made before its contents.
  expect(result.missing).toEqual([{ value: null }, { value: null }]);
  expect(result.saved).toEqual({ value: result.disk });
  expect(result.again).toEqual(result.saved);
  expect(result.other).toEqual({ error: "This saved disk belongs to a different computer" });
  expect(result.later).toEqual({ error: "This computer was saved by a different version of Kandelo" });
  expect(Object.keys(result.damaged)).toHaveLength(8);
  for (const [label, outcome] of Object.entries(result.damaged)) {
    expect(outcome, label).toEqual({ error: "This computer's disk record is damaged; refusing to replace its files" });
  }
});

test("a downloaded KIFS v3 image becomes the disk without a copy, and an unfinished disk goes", async ({ page }) => {
  await page.goto("/trap-signal-test.html");
  const result = await page.evaluate(async urls => {
    const { moveImageIntoDisk, removeUnfinishedDisk } = await import(urls.disk);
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
    const staged = (await names()).filter(file => file.startsWith("source-"));
    const moved = await moveImageIntoDisk(name, source);
    // The source has given its file away, so removing it is nothing to do.
    await source.remove();
    const afterMove = await names();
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
    return { name, sibling, staged: staged.length, moved, afterMove, same: disk.length === image.length && disk.every((byte, at) => byte === image[at]),
      olderMoved, olderKept, unmovableError, unmovableKept, afterCleanup };
  }, urls);
  expect(result.staged).toBe(1);
  expect(result.moved).toBe(true);
  expect(result.afterMove).toEqual([`${result.name}.g0.volume`]);
  expect(result.same).toBe(true);
  expect(result).toMatchObject({ olderMoved: false, olderKept: 4096, unmovableError: "TypeError", unmovableKept: 200_000 });
  expect(result.afterCleanup).toEqual([`${result.sibling}.g0.volume`]);
});
