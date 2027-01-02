import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";
import { setInternalsOpen } from "./support/dock";

// The worktree's partial image (`./run.sh partial <image> <pkg>...`), served by
// the dev server as its own gallery computer (vite/dev-partial-image.ts). These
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

test("the partial image boots as its own computer with only its activities", async ({ page }) => {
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
  await expect(panel.locator("[data-image-activity]")).not.toHaveCount(0);
  const shown: (string | null)[] = [];
  for (const category of await panel.getByRole("group", { name: "Activity categories" }).getByRole("button").all()) {
    await category.click();
    await expect(category).toHaveAttribute("aria-pressed", "true");
    for (const row of await panel.locator("[data-image-activity]").all()) shown.push(await row.getAttribute("data-image-activity"));
  }
  expect(shown.sort()).toEqual([...manifest!.activities].sort());

  await page.screenshot({ path: test.info().outputPath("partial-image-activities.png") });

  // Nothing the partial route served went into Cache Storage.
  expect((await cachedUrls(page)).filter((url) => url.includes("@kandelo-partial"))).toEqual([]);
  expect(errors).toEqual([]);
});

// `/etc/kandelo/demo.json` of the shell names a size for Node.js and none for
// the shell itself.
for (const [profile, requires, mebibytes] of [["shell", undefined, 1024], ["node", "node-browser-bundle", 256]] as const) {
  test(`a program of ${profile} may use ${mebibytes} MiB of memory`, async ({ page }) => {
    test.skip(manifest?.image !== "shell" || (requires !== undefined && !manifest.packages.includes(requires)),
      `needs a partial shell with ${requires ?? "a terminal"}`);
    test.setTimeout(360_000);
    await page.goto(`/?vfs=${encodeURIComponent(PARTIAL_URL)}&profile=${profile}`);
    await ready(page);
    // In KiB. The top of a program's memory holds what it shares with the
    // kernel, so its own ends a little below.
    const limit = await runTerminalCommand(page, "ulimit -v");
    const kibibytes = Number(limit.output.trim().split("\n").at(-1));
    expect(kibibytes, limit.output).toBeLessThanOrEqual(mebibytes * 1024);
    expect(kibibytes, limit.output).toBeGreaterThan(mebibytes * 1024 * 0.9);
  });
}

test("a new computer keeps its files, and one from before KIFS v3 is refused and kept", async ({ page }) => {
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
sync`);
  expect(stats.exitCode, stats.output).toBe(0);
  expect(stats.output).toMatch(/\s1048576\s/);
  expect(prompts).toEqual([]);
  await expectFilesystemVersion(page, "KIFS v3");
  const newComputerUrl = page.url();
  const newComputerId = new URL(newComputerUrl).searchParams.get("computer");
  expect(newComputerId).toMatch(/^[0-9a-f-]{36}$/);
  await page.goto(newComputerUrl);
  await ready(page);
  await expectFilesystemVersion(page, "KIFS v3");
  const newComputer = await runTerminalCommand(page, 'cat "$HOME/kifs-fresh-marker"');
  expect(newComputer.exitCode).toBe(0);
  expect(newComputer.output).toContain("fresh v3");

  // A Library computer with the files that Kandelo had for one before KIFS v3.
  await page.goto("/trap-signal-test.html");
  const module = (path: string) => `/@fs${resolve(import.meta.dirname, "../../..", path)}`;
  const urls = { storage: module("host/src/kernel/browser/computer-storage.ts"), store: module("web-libs/kandelo-session/src/browser-computer-store.ts") };
  const olderFiles = (id: string, write: boolean) => page.evaluate(async ({ id, write, urls }) => {
    const { browserComputerStorageName, browserPersistenceDirectory } = await import(urls.storage);
    const name = browserComputerStorageName(id);
    const parent = await browserPersistenceDirectory(name) as FileSystemDirectoryHandle;
    if (write) {
      for (const file of [`${name}.base`, `${name}.base.json`, `${name}_j-${id}.journal`, `${name}_j-${id}.activation0`]) {
        const writer = await (await parent.getFileHandle(file, { create: true })).createWritable();
        await writer.write("somebody's work");
        await writer.close();
      }
    }
    const contents: string[] = [];
    for await (const file of (parent as any).values()) contents.push(`${file.name.slice(name.length)}: ${await (await file.getFile()).text()}`);
    return contents.sort();
  }, { id, write, urls });
  const olderId = await page.evaluate(async ({ newComputerId, urls }) => {
    const store = new (await import(urls.store)).BrowserComputerStore();
    const source = await store.read(newComputerId);
    const older = await store.create(source.descriptor, "temporary", source.profileId);
    await store.update(older.id, { partialImageSha256: source.partialImageSha256 });
    await store.markFilesystemInitialized(older.id);
    return older.id as string;
  }, { newComputerId, urls });
  const before = await olderFiles(olderId, true);
  expect(before).toHaveLength(4);
  await page.goto(`/?computer=${olderId}`);
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "error", { timeout: 120_000 });
  await expect(page.locator("body")).toContainText("saved by an earlier version of Kandelo");
  await page.goto("/trap-signal-test.html");
  expect(await olderFiles(olderId, false)).toEqual(before);
  expect(prompts).toEqual([]);
  if (selectedKernel !== undefined) {
    const loads = await page.evaluate(() => Number(sessionStorage.getItem("kifs-qualification-kernel-loads")));
    expect(loads).toBeGreaterThanOrEqual(2);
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
