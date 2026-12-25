import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { resolveBinary } from "../../../host/src/binary-resolver";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";
import { setInternalsOpen } from "./support/dock";

// The worktree's partial image (`./run.sh partial <image> <pkg>...`), served by
// the dev server as its own gallery machine (vite/dev-partial-image.ts). These
// tests run against whatever partial image this worktree built, and skip when
// there is none.
const manifestPath = resolve(import.meta.dirname, "../../../local-binaries/partial/partial.json");
const manifest: { image: string; sha256: string; packages: string[]; activities: string[] } | null =
  existsSync(manifestPath) ? JSON.parse(readFileSync(manifestPath, "utf8")) : null;

test.skip(manifest === null, "no partial image is built in this worktree");
test.use({ actionTimeout: 30_000 });

const PARTIAL_URL = "/@kandelo-partial/image.kandelo-disk";

async function expectFilesystemVersion(page: Page, version: RegExp | string) {
  await setInternalsOpen(page, true);
  const internals = page.getByRole("dialog", { name: "Internals", exact: true });
  await internals.getByRole("tab", { name: "Config", exact: true }).click();
  const configuration = internals.getByRole("table", { name: "Filesystem configuration", exact: true });
  const row = configuration.getByRole("rowheader", { name: "Filesystem version", exact: true }).locator("..");
  await expect(row.getByRole("cell")).toHaveText(version);
  await setInternalsOpen(page, false);
}

async function ready(page: Page) {
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 180_000 });
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 120_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);
}

async function cachedUrls(page: Page): Promise<string[]> {
  return page.evaluate(async () => {
    const urls: string[] = [];
    for (const name of await caches.keys()) {
      for (const request of await (await caches.open(name)).keys()) urls.push(request.url);
    }
    return urls;
  });
}

test("the new and legacy partial image URLs serve the same uncached disk", async ({ page }) => {
  const response = await page.request.get(PARTIAL_URL);
  const legacy = await page.request.get("/@kandelo-partial/image.vfs.zst");
  for (const image of [response, legacy]) {
    expect(image.status()).toBe(200);
    expect(image.headers()["content-type"]).toBe("application/octet-stream");
    expect(image.headers()["cache-control"]).toBe("no-store");
    expect(image.headers()["x-kandelo-partial-image-sha256"]).toBe(manifest!.sha256);
  }
  expect(await legacy.body()).toEqual(await response.body());
});

test("the partial image boots as its own machine with only its activities", async ({ page }) => {
  // A derived partial image (LAMP, WordPress, ...) boots its own services
  // rather than the maker login this test drives.
  test.skip(manifest?.image !== "shell", "drives the partial shell's login terminal");
  test.setTimeout(360_000);
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(`/?vfs=${encodeURIComponent(PARTIAL_URL)}&profile=shell`);
  await ready(page);

  // The named packages' programs run from the image; an unselected one is absent.
  for (const [pkg, command, expected] of [
    ["tmux", "tmux -V", /tmux \d/],
    ["vim-browser-bundle", "vim --version | head -n 1", /VIM - Vi IMproved/],
    ["kandelo-sdk-browser-bundle", "cc --version", /clang version/i],
    ["less", "less --version | head -n 1", /less \d+/],
    ["dosbox-pure", "dosbox-pure --info", /CPU: x86 interpreter/],
  ] as const) {
    if (!manifest!.packages.includes(pkg)) continue;
    expect((await runTerminalCommand(page, command)).output).toMatch(expected);
  }
  const cert = await runTerminalCommand(page, "grep -m 1 -- '^-----BEGIN CERTIFICATE-----$' /etc/ssl/certs/ca-certificates.crt");
  expect(cert.exitCode).toBe(0);
  expect(cert.output).toContain("-----BEGIN CERTIFICATE-----");

  // This suite accepts any selected package set. Presence must follow the
  // manifest; assuming ffmpeg is absent rejects valid graphics partials.
  const ffmpeg = (await runTerminalCommand(page, "command -v ffmpeg || echo NO_FFMPEG")).output;
  if (manifest!.packages.includes("ffmpeg")) expect(ffmpeg).toMatch(/\/usr\/bin\/ffmpeg/);
  else expect(ffmpeg).toContain("NO_FFMPEG");

  // The activity list is the image's own: exactly the activities it kept.
  await page.getByRole("button", { name: "Activities", exact: true }).click();
  const panel = page.getByRole("region", { name: "Installed activities" });
  for (const activity of manifest!.activities.filter((id) => id !== "shell")) {
    await expect(panel.locator(`[data-image-activity="${activity}"]`)).toBeVisible();
  }
  for (const absent of ["quake", "scummvm", "freeciv", "ffplay"]) {
    if (!manifest!.activities.includes(absent)) {
      await expect(panel.locator(`[data-image-activity="${absent}"]`)).toHaveCount(0);
    }
  }

  await page.screenshot({ path: test.info().outputPath("partial-image-activities.png") });

  // Nothing the partial route served went into Cache Storage.
  expect((await cachedUrls(page)).filter((url) => url.includes("@kandelo-partial"))).toEqual([]);
  expect(errors).toEqual([]);
});

test("new computers boot journaled KIFS v3 and saved computers keep their format", async ({ page }) => {
  test.skip(manifest?.image !== "shell", "checks the built shell's filesystem capacity");
  test.setTimeout(240_000);
  const selectedKernel = process.env.KANDELO_KIFS_BENCH_KERNEL;
  const kernel = readFileSync(selectedKernel ?? resolveBinary("kernel.wasm"));
  const kernelBytes = kernel.toString("base64");
  if (selectedKernel !== undefined) {
    // A persistent profile can route assets through its service worker before
    // Playwright sees them. Pin the bytes at the app's kernel asset request.
    await page.addInitScript(encoded => {
      const fetchAsset = globalThis.fetch.bind(globalThis);
      globalThis.fetch = (input, init) => {
        const url = new URL(input instanceof Request ? input.url : input, location.href);
        if (url.origin !== location.origin || !/\/(?:kandelo[-_])?kernel\.wasm$/.test(url.pathname)) {
          return fetchAsset(input, init);
        }
        const loads = Number(sessionStorage.getItem("kifs-qualification-kernel-loads") ?? "0");
        sessionStorage.setItem("kifs-qualification-kernel-loads", String(loads + 1));
        const bytes = Uint8Array.from(atob(encoded), char => char.charCodeAt(0));
        return Promise.resolve(new Response(bytes, { headers: { "content-type": "application/wasm" } }));
      };
    }, kernelBytes);
  }
  const search = new URLSearchParams({
    vfs: PARTIAL_URL,
    profile: "shell",
  });
  const errors: string[] = [];
  const prompts: string[] = [];
  page.on("pageerror", error => errors.push(error.message));
  page.on("dialog", async dialog => {
    prompts.push(dialog.message());
    await dialog.dismiss();
  });
  await page.goto(`/?${search}`);
  try {
    await ready(page);
  } catch (error) {
    const pageText = await page.locator("body").innerText();
    throw new Error(`Partial shell boot at ${page.url()} failed\n${errors.join("\n")}\n${pageText}`, { cause: error });
  }
  const stats = await runTerminalCommand(page, `set -eu
df -Pk / | tail -n 1
printf 'fresh v3\\n' > "$HOME/kifs-fresh-marker"
sync
printf 'LOGIN %s %s %s\n' "$(id -u)" "$(id -g)" "$HOME"`);
  expect(stats.exitCode, stats.output).toBe(0);
  expect(stats.output).toMatch(/\s1048576\s/);
  expect(prompts).toEqual([]);
  await expectFilesystemVersion(page, "KIFS v3");
  const newComputerUrl = page.url();
  const newComputerId = new URL(newComputerUrl).searchParams.get("computer");
  expect(newComputerId).toMatch(/^[0-9a-f-]{36}$/);
  const login = /LOGIN (\d+) (\d+) (\/[^\s]+)/.exec(stats.output);
  expect(login).toBeTruthy();

  // Use the same composed package base and manifest metadata to install a
  // separate legacy computer. First verify an ordinary boot keeps the saved
  // format, then request conversion of the same computer.
  await page.goto("/trap-signal-test.html");
  // A computer saved in the older format starts from an image in that format.
  await page.exposeFunction("toOlderFormat", (image: string) => {
    const filesystem = KandeloImageFs.create();
    try {
      filesystem.loadImage(Uint8Array.from(Buffer.from(image, "base64")));
      // Smaller than a new computer's disk, so that an upgrade shows.
      filesystem.setImageCapacity(512 * 1024 * 1024);
      return Buffer.from(filesystem.exportContainer()).toString("base64");
    } finally { filesystem.reset(); }
  });
  const storageUrl = "/@fs/" + resolve(import.meta.dirname, "../../../host/src/browser-computer-storage.ts");
  const { identity, legacyId, legacyName } = await page.evaluate(async ({ newComputerId, uid, gid, home, hostUrl, imageUrl, machineUrl, profileUrl, lazyUrl, kernelBytes, storageUrl, storeUrl }) => {
    const { BrowserKernel } = await import(hostUrl);
    const api = await import(imageUrl);
    const { imageOwnedLazyAssetDirectory } = await import(lazyUrl);
    const { browserComputerStorageName, browserPersistenceDirectory } = await import(storageUrl);
    const { BrowserComputerStore } = await import(storeUrl);
    const { readDiskMachine } = await import(machineUrl);
    const { detectRuntimeMemoryProfile } = await import(profileUrl);
    const store = new BrowserComputerStore();
    const source = await store.read(newComputerId);
    const legacyComputer = await store.create(source.descriptor, "temporary", source.profileId);
    await store.update(legacyComputer.id, { partialImageSha256: source.partialImageSha256 });
    const name = browserComputerStorageName(source.id);
    const legacyName = browserComputerStorageName(legacyComputer.id);
    const parent = await browserPersistenceDirectory(name);
    // The page checks an older computer's files against what it was made for.
    const identity = JSON.stringify({
      vfsUrl: source.descriptor.mounts.find((mount: { path: string }) => mount.path === "/").ref,
      partialImageSha256: source.partialImageSha256, profileId: source.profileId, appPath: "/computer", proto: "http",
      preforkServiceProcesses: detectRuntimeMemoryProfile(
        { userAgent: navigator.userAgent, maxTouchPoints: navigator.maxTouchPoints }).preforkServiceProcesses,
      mounts: source.descriptor.mounts, persistenceMode: "resizable",
    });
    let composition;
    const redoFiles = [];
    for await (const [filename, handle] of parent.entries()) {
      if (filename.includes(".base") || filename.endsWith(".journal") || filename.endsWith(".json")) throw new Error("the new computer keeps " + filename);
      if (filename.startsWith(name + ".") && filename.endsWith(".volume-redo") && handle.kind === "file") {
        redoFiles.push(await handle.getFile());
      }
    }
    if (redoFiles.length !== 1 || redoFiles[0]!.size <= 8192) {
      throw new Error("the app's synced marker did not reach the saved redo log");
    }
    const magic = new Uint8Array(await redoFiles[0]!.slice(0, 8).arrayBuffer());
    if (new TextDecoder().decode(magic) !== "KIFSWAL\x02") throw new Error("unexpected saved redo revision");
    const kernelWasm = Uint8Array.from(atob(kernelBytes), char => char.charCodeAt(0)).buffer;
    const lazyAssetDirectory = imageOwnedLazyAssetDirectory(source.lazyAddresses.assets);
    const reader = new BrowserKernel();
    let raw: Uint8Array;
    try {
      await reader.initFromSavedDisk({ kernelWasm, lazyAssetDirectory, diskName: name, persistentComputerName: name });
      composition = await readDiskMachine(reader, { profileId: source.profileId, source: null }, true);
      const image = new Blob([await reader.exportRootfsImage()]);
      const url = await new Promise<string>(done => {
        const file = new FileReader();
        file.onload = () => done(file.result as string);
        file.readAsDataURL(image);
      });
      const older: string = await (window as any).toOlderFormat(url.slice(url.indexOf(",") + 1));
      raw = Uint8Array.from(atob(older), char => char.charCodeAt(0));
    } finally { await reader.destroy(); }
    function* chunks() {
      for (let offset = 0; offset < raw.length; offset += 65536) yield raw.subarray(offset, offset + 65536);
    }
    const legacy = await api.saveFixedPersistenceImageStream(legacyName, identity,
      { chunks: chunks(), payloadLength: raw.length },
      source.lazyAddresses.assets, { ...composition, lazyUrlBase: source.lazyAddresses.urlBase });
    let output = "";
    const capture = (data: Uint8Array) => { output += new TextDecoder().decode(data); };
    const host = new BrowserKernel({ onStdout: capture, onStderr: capture });
    try {
      await host.initFromOpfsImage({ kernelWasm, lazyAssetDirectory, vfsImageFile: legacy.file, persistentImageBinding: legacy.persistentImageBinding,
        persistentComputerName: legacyName, experimentalResizablePersistenceName: legacy.journalName, kifsUpgradeProfile: "legacy" });
      const bash = await host.spawnFromVfs("/bin/bash", ["bash", "--noprofile", "--norc", "-c", `set -eu
export PATH=/bin:/usr/bin
cd "$1"
printf 'persisted through upgrade\n' > kifs-saved-marker
ln kifs-saved-marker kifs-saved-alias
sync
stat -c 'SAVED_INODE %i %h %a %u %g' kifs-saved-marker
df -Pk / | tail -n 1`, "bash", home], { uid, gid });
      const code = await bash.exit;
      if (code !== 0 || !/\s524288\s/.test(output)) throw new Error(`legacy shell seed failed (${code}): ${output}`);
      await api.markFixedPersistenceJournalInitialized(legacyName, identity, legacy);
      await store.markFilesystemInitialized(legacyComputer.id);
    } finally { await host.destroy(); }
    if (host.getPersistenceShutdownFailure()) throw new Error(host.getPersistenceShutdownFailure());
    const match = /SAVED_INODE [0-9 ]+/.exec(output);
    if (!match) throw new Error("missing saved inode identity: " + output);
    return { identity: match[0].trim(), legacyId: legacyComputer.id, legacyName };
  }, { newComputerId, uid: Number(login![1]), gid: Number(login![2]), home: login![3]!,
    machineUrl: "/@fs/" + resolve(import.meta.dirname, "../pages/kandelo/kernel-host/persistent-image-boot-metadata.ts"),
    profileUrl: "/@fs/" + resolve(import.meta.dirname, "../../../host/src/runtime-memory-profile.ts"), storageUrl, storeUrl: "/@fs/" + resolve(import.meta.dirname, "../../../web-libs/kandelo-session/src/browser-computer-store.ts"),
    kernelBytes, hostUrl: "/@fs/" + resolve(import.meta.dirname, "../../../host/src/browser-kernel-host.ts"),
    lazyUrl: "/@fs/" + resolve(import.meta.dirname, "../lib/init/image-owned-runtime-urls.ts"),
    imageUrl: "/@fs/" + resolve(import.meta.dirname, "../pages/kandelo/kernel-host/fixed-persistence-image.ts") });
  const appUrl = "/?computer=" + legacyId;
  await page.goto(appUrl + "&experimentalKifsV3=1");
  await ready(page);
  const checkSavedFiles = `set -eu
cd "$HOME"
test "$(cat kifs-saved-alias)" = "persisted through upgrade"
stat -c 'SAVED_INODE %i %h %a %u %g' kifs-saved-marker kifs-saved-alias
df -Pk / | tail -n 1`;
  const legacy = await runTerminalCommand(page, checkSavedFiles);
  expect(legacy.exitCode, legacy.output).toBe(0);
  expect(legacy.output.split(identity!).length - 1).toBe(2);
  expect(legacy.output).toMatch(/\s524288\s/);
  await expectFilesystemVersion(page, /^KIFS v[12]$/);

  // Prepare the v3 generation through the shared host API. The app itself
  // only opens the saved format, including when given the old query parameter.
  await page.goto("/trap-signal-test.html");
  await page.evaluate(async ({ legacyName, hostUrl, imageUrl, lazyUrl, kernelBytes, storageUrl }) => {
    const { BrowserKernel } = await import(hostUrl);
    const { loadFixedPersistenceImageHandle } = await import(imageUrl);
    const { imageOwnedLazyAssetDirectory } = await import(lazyUrl);
    const parent = await (await import(storageUrl)).browserPersistenceDirectory(legacyName);
    const manifest = JSON.parse(await (await (await parent.getFileHandle(legacyName + ".base.json")).getFile()).text());
    const installed = await loadFixedPersistenceImageHandle(legacyName, manifest.identity);
    if (!installed?.journalInitialized) throw new Error("legacy computer is missing");
    const kernelWasm = Uint8Array.from(atob(kernelBytes), char => char.charCodeAt(0)).buffer;
    const host = new BrowserKernel();
    try {
      await host.initFromOpfsImage({ kernelWasm, vfsImageFile: installed.file, persistentImageBinding: installed.persistentImageBinding,
        lazyAssetDirectory: imageOwnedLazyAssetDirectory(installed.lazyAssets), persistentComputerName: legacyName,
        experimentalResizablePersistenceName: installed.journalName, requireExistingRootfsPersistence: true,
        kifsUpgradeProfile: "development" });
      if (host.getRootfsFormatVersion() !== 3) throw new Error("test upgrade did not mount KIFS v3");
    } finally { await host.destroy(); }
    if (host.getPersistenceShutdownFailure()) throw new Error(host.getPersistenceShutdownFailure());
  }, { legacyName, kernelBytes, storageUrl, hostUrl: "/@fs/" + resolve(import.meta.dirname, "../../../host/src/browser-kernel-host.ts"),
    lazyUrl: "/@fs/" + resolve(import.meta.dirname, "../lib/init/image-owned-runtime-urls.ts"),
    imageUrl: "/@fs/" + resolve(import.meta.dirname, "../pages/kandelo/kernel-host/fixed-persistence-image.ts") });
  await page.goto(appUrl);
  const status = page.locator(".kdock-status-text");
  await expect(status).toHaveAttribute("data-status", /^(running|error)$/, { timeout: 120_000 });
  if (await status.getAttribute("data-status") === "error") {
    throw new Error("Activated shell boot failed: " + await page.locator("body").innerText());
  }
  await ready(page);
  const restored = await runTerminalCommand(page, checkSavedFiles);
  expect(restored.exitCode, restored.output).toBe(0);
  expect(restored.output.split(identity!).length - 1).toBe(2);
  expect(restored.output).toMatch(/\s1048576\s/);
  await expectFilesystemVersion(page, "KIFS v3");

  await page.goto("/trap-signal-test.html");
  await page.evaluate(async ({ legacyName, imageUrl, storageUrl }) => {
    const parent = await (await import(storageUrl)).browserPersistenceDirectory(legacyName);
    const manifest = JSON.parse(await (await (await parent.getFileHandle(legacyName + ".base.json")).getFile()).text());
    const copies = [];
    for (const suffix of ["activation0", "activation1"]) {
      const name = manifest.journalName + "." + suffix;
      copies.push({ name, bytes: await (await (await parent.getFileHandle(name)).getFile()).arrayBuffer() });
      await parent.removeEntry(name);
    }
    let refused = false;
    try {
      await (await import(imageUrl)).loadFixedPersistenceImageHandle(legacyName, manifest.identity);
    } catch (error) {
      if (!String(error).includes("Cannot prove the latest writable journal generation")) throw error;
      refused = true;
    } finally {
      for (const { name, bytes } of copies) {
        const writer = await (await parent.getFileHandle(name, { create: true })).createWritable();
        await writer.write(bytes);
        await writer.close();
      }
    }
    if (!refused) throw new Error("manifest accepted the computer after both activation controls were lost");
    let retired = false;
    try { await parent.getFileHandle(manifest.journalName + ".journal"); }
    catch (error) {
      if (!(error instanceof DOMException && error.name === "NotFoundError")) throw error;
      retired = true;
    }
    if (!retired) throw new Error("confirmed migration retained its owned legacy journal");
  }, { legacyName, storageUrl, imageUrl: "/@fs/" + resolve(import.meta.dirname, "../pages/kandelo/kernel-host/fixed-persistence-image.ts") });
  await page.goto(appUrl);
  await ready(page);
  const reopened = await runTerminalCommand(page, 'stat -c "SAVED_INODE %i %h %a %u %g" "$HOME/kifs-saved-alias"');
  expect(reopened.exitCode, reopened.output).toBe(0);
  expect(reopened.output).toContain(identity);
  await expectFilesystemVersion(page, "KIFS v3");
  await page.goto(newComputerUrl);
  await ready(page);
  await expectFilesystemVersion(page, "KIFS v3");
  const newComputer = await runTerminalCommand(page, 'cat "$HOME/kifs-fresh-marker"');
  expect(newComputer.exitCode).toBe(0);
  expect(newComputer.output).toContain("fresh v3");
  expect(prompts).toEqual([]);
  if (selectedKernel !== undefined) {
    const loads = await page.evaluate(() => Number(sessionStorage.getItem("kifs-qualification-kernel-loads")));
    expect(loads).toBeGreaterThanOrEqual(4);
  }
});

test("the gallery lists the partial image first, by what it carries", async ({ page }) => {
  test.setTimeout(360_000);
  await page.goto(`/?vfs=${encodeURIComponent(PARTIAL_URL)}`);
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 300_000 });
  await page.getByRole("button", { name: "Library", exact: true }).click();
  await page.getByRole("button", { name: "+ New computer", exact: true }).click();
  const named = manifest!.packages.length === 0 ? "the base only" : manifest!.packages.join(", ");
  await expect(page.getByText(`Partial ${manifest!.image} + ${named}`).first()).toBeVisible();
  await page.screenshot({ path: test.info().outputPath("partial-image-gallery.png") });
});
