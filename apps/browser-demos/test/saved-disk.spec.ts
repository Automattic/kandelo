/** A new computer's disk, in real browser storage. */
import { resolve } from "node:path";
import { expect } from "../playwright-test";
import { opfsTest as test } from "./support/opfs-page";

const module = (name: string) => `/@fs${resolve(import.meta.dirname, "../pages/kandelo/kernel-host", name)}`;
const urls = { disk: module("saved-disk.ts"), source: module("opfs-source-image.ts"),
  leases: `/@fs${resolve(import.meta.dirname, "../../../host/src/owner/browser/persistence-computer-lease.ts")}` };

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
    // A KIFS v3 computer made before 2026-12-25 has the same record beside its image.
    const beside = await (await parent.getFileHandle(`${name}.base.json`, { create: true })).createWritable();
    await beside.write(JSON.stringify({ lazyAssets: assets, composition: { lazyUrlBase: "https://older.invalid/" } }));
    await beside.close();
    const older = await recordedLazyAddresses(name);
    try {
      return { assets, missing, older,
        whole: await read(JSON.stringify({ lazyAssets: assets, composition: { lazyUrlBase: "https://images.invalid/" } })),
        partly: await read(JSON.stringify({ lazyAssets: { ...assets, manifestUrl: 1 }, composition: { lazyUrlBase: "https://images.invalid/" } })),
        damaged: [await read(""), await read("{"), await read("null"), await read("[]")] };
    } finally { for (const kind of ["disk", "base"]) await parent.removeEntry(`${name}.${kind}.json`); }
  }, urls);
  expect(result.missing).toEqual({});
  expect(result.older).toEqual({ urlBase: "https://older.invalid/", assets: result.assets });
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
    await moveImageIntoDisk(name, source);
    // The source has given its file away, so removing it is nothing to do.
    await source.remove();
    const afterMove = await names();
    const present = [before, await hasDiskFiles(name), await hasDiskFiles(sibling)];
    const disk = new Uint8Array(await (await (await parent.getFileHandle(`${name}.g0.volume`)).getFile()).arrayBuffer());

    const olderSource = await stage(older);
    const olderError = await moveImageIntoDisk(sibling, olderSource).then(() => null, (error: Error) => error.message);
    const olderKept = (await olderSource.file.getFile()).size;
    await olderSource.remove();

    const unmovable = await stage(image);
    Object.defineProperty(unmovable.file, "move", { value: undefined });
    const unmovableError = await moveImageIntoDisk(sibling, unmovable).then(() => null, (error: Error) => error.name);
    const unmovableKept = (await unmovable.file.getFile()).size;
    await unmovable.remove();

    for (const file of [`${name}.g0.volume-redo`, `${name}.activation0`, `${name}.disk.json`, `${sibling}.g0.volume`]) {
      await parent.getFileHandle(file, { create: true });
    }
    await removeUnfinishedDisk(name);
    const afterCleanup = await names();
    await parent.removeEntry(`${sibling}.g0.volume`);
    // What a computer from before KIFS v3 has is somebody's work.
    const refusals = [];
    for (const file of [`${name}.journal`, `${name}.base`, `${name}.g0.seal`, `${name}_j-${id}.journal`]) {
      await parent.getFileHandle(file, { create: true });
      refusals.push([await hasDiskFiles(name), await removeUnfinishedDisk(name).then(() => null, (error: Error) => error.name), (await names()).includes(file)]);
      await parent.removeEntry(file);
    }
    return { name, sibling, present, staged: staged.length, refusals, afterMove, same: disk.length === image.length && disk.every((byte, at) => byte === image[at]),
      olderError, olderKept, unmovableError, unmovableKept, afterCleanup };
  }, urls);
  expect(result.staged).toBe(1);
  expect(result.present).toEqual([false, true, false]);
  expect(result.afterMove).toEqual([`${result.name}.g0.volume`]);
  expect(result.same).toBe(true);
  expect(result).toMatchObject({ olderError: expect.stringContaining("not a KIFS v3 image"), olderKept: 4096, unmovableError: "TypeError", unmovableKept: 200_000 });
  expect(result.afterCleanup).toEqual([`${result.sibling}.g0.volume`]);
  expect(result.refusals).toEqual(Array(4).fill([true, "OlderComputerError", true]));
});

test("a saved computer refuses boot-link inputs and a protected candidate", async ({ page }) => {
  await page.goto("/trap-signal-test.html");
  const rejected = await page.evaluate(async (url) => {
    const { assertSavedComputerBootAllowed } = await import(url);
    const refuses = (candidate: boolean, boot: object) => {
      try {
        assertSavedComputerBootAllowed(candidate, boot);
        return false;
      } catch {
        return true;
      }
    };
    return {
      plain: refuses(false, {}),
      protectedCandidate: refuses(true, {}),
      bootInput: refuses(false, { inputs: [{ id: "script" }] }),
      script: refuses(false, { parameters: { runScript: "script" } }),
    };
  }, urls.disk);
  expect(rejected).toEqual({
    plain: false,
    protectedCandidate: true,
    bootInput: true,
    script: true,
  });
});

test("a computer opens in one tab at a time", async ({ page: first }) => {
  const context = first.context();
  const second = await context.newPage();
  const fixtureUrl = "/trap-signal-test.html";
  await Promise.all([first.goto(fixtureUrl), second.goto(fixtureUrl)]);
  await first.evaluate(async (moduleUrl) => {
    const { acquireBrowserPersistenceComputerLease } = await import(moduleUrl);
    (window as Window & { releasePersistenceLease?: () => Promise<void> }).releasePersistenceLease =
      await acquireBrowserPersistenceComputerLease("computer-lease-probe");
  }, urls.leases);
  const blocked = await second.evaluate(async (moduleUrl) => {
    const { acquireBrowserPersistenceComputerLease } = await import(moduleUrl);
    try {
      const release = await acquireBrowserPersistenceComputerLease("computer-lease-probe");
      await release();
      return false;
    } catch (error) {
      return error instanceof Error && error.message.includes("already running in another tab");
    }
  }, urls.leases);
  expect(blocked).toBe(true);
  await first.evaluate(async () => {
    await (window as Window & { releasePersistenceLease?: () => Promise<void> }).releasePersistenceLease?.();
  });
  await second.evaluate(async (moduleUrl) => {
    const { acquireBrowserPersistenceComputerLease } = await import(moduleUrl);
    (window as Window & { releasePersistenceLease?: () => Promise<void> }).releasePersistenceLease =
      await acquireBrowserPersistenceComputerLease("computer-lease-probe");
  }, urls.leases);
  await second.close();
  const third = await context.newPage();
  await third.goto(fixtureUrl);
  const reacquired = await third.evaluate(async (moduleUrl) => {
    const { acquireBrowserPersistenceComputerLease } = await import(moduleUrl);
    const release = await acquireBrowserPersistenceComputerLease("computer-lease-probe");
    await release();
    return true;
  }, urls.leases);
  expect(reacquired).toBe(true);
});
