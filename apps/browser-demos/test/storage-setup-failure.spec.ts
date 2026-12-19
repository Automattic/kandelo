import { createServer, type Server } from "node:http";
import { resolve } from "node:path";
import { expect, test, type Page } from "../playwright-test";

// What the setup screens show when the browser cannot install Kandelo's
// service worker or store its data. Each engine is constrained the way it
// allows: Firefox through its quota-manager limit, Chromium through the
// DevTools quota override. Playwright cannot lower WebKit's quota, so WebKit
// covers its private (ephemeral) storage, which refuses the origin private
// file system.

const storeUrl = "/@fs/" + resolve(import.meta.dirname, "../../../web-libs/kandelo-session/src/browser-computer-store.ts");
const STORAGE_HEADING = /Storage for this site is (likely )?full/;

async function fillOriginPrivateFileSystem(page: Page): Promise<string> {
  return page.evaluate(async () => {
    const root = await navigator.storage.getDirectory();
    const directory = await root.getDirectoryHandle("fill", { create: true });
    let index = 0;
    for (const size of [4 << 20, 1 << 20, 256 << 10, 64 << 10, 16 << 10, 4 << 10]) {
      for (;;) {
        try {
          const writable = await (await directory.getFileHandle(`f${index++}`, { create: true })).createWritable();
          await writable.write(new Uint8Array(size).fill(7));
          await writable.close();
        } catch (error) {
          if (size === 4 << 10) return String(error);
          break;
        }
      }
    }
    return "never refused";
  });
}

function controlled(page: Page) {
  return page.waitForFunction(() => navigator.serviceWorker.controller !== null, undefined, { timeout: 60_000 });
}

test("Firefox: another port filling the shared limit is named before and after the install fails", async ({ playwright, browserName, baseURL }, testInfo) => {
  test.skip(browserName !== "firefox", "Firefox groups storage across the ports of a host");
  const launchOptions = (testInfo.project.use as { launchOptions?: { firefoxUserPrefs?: Record<string, unknown> } }).launchOptions ?? {};
  // A 50 MiB global limit gives each storage group 10 MiB (Firefox's minimum
  // group limit), so a sibling port can fill the group quickly.
  const browser = await playwright.firefox.launch({
    ...launchOptions,
    firefoxUserPrefs: { ...launchOptions.firefoxUserPrefs, "dom.quotaManager.temporaryStorage.fixedLimit": 50 * 1024 },
  });
  const sibling: Server = createServer((_request, response) => {
    response.writeHead(200, { "content-type": "text/html" });
    response.end("<!doctype html><title>Another server on this host</title>");
  });
  await new Promise<void>(done => sibling.listen(0, "127.0.0.1", done));
  try {
    const port = (sibling.address() as { port: number }).port;
    const appUrl = new URL("/", baseURL);
    const context = await browser.newContext();
    const other = await context.newPage();
    await other.goto(`http://127.0.0.1:${port}/`);
    expect(await fillOriginPrivateFileSystem(other)).toContain("QuotaExceededError");

    const page = await context.newPage();
    await page.goto(appUrl.href);
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Storage for this site is full", { timeout: 60_000 });
    await expect(page.getByText("Before Kandelo starts")).toBeVisible();
    await expect(page.getByText(/1\.0 MiB test write was refused: QuotaExceededError/)).toBeVisible();
    await expect(page.getByText(/Most of the space is therefore used by other addresses in the same group/)).toBeVisible();
    await expect(page.getByText(/every port of 127\.0\.0\.1 together/)).toBeVisible();
    const alternate = `http://localhost:${appUrl.port}/`;
    await expect(page.getByRole("link", { name: alternate })).toHaveAttribute("href", alternate);
    await expect(page.getByText("Kandelo could not read all of its storage at this address, so it cannot list what is there.")).toBeVisible();

    await page.getByRole("button", { name: "Start Kandelo anyway" }).click();
    await expect(page.getByRole("heading", { level: 1 })).toHaveText("Storage for this site is likely full", { timeout: 60_000 });
    await expect(page.getByText("Kandelo could not start")).toBeVisible();
    await expect(page.getByText("Likely cause, based on the checks below.")).toBeVisible();
    const details = page.locator("details.kstorage-details");
    await details.getByText("Technical details").click();
    await expect(details).toContainText("encountered an error during installation");
    await expect(details).toContainText('"outcome":"quota-exceeded"');

    // Freeing the other port's data is what lets this address install.
    await other.evaluate(async () => (await navigator.storage.getDirectory()).removeEntry("fill", { recursive: true }));
    await page.getByRole("button", { name: "Try again" }).click();
    await controlled(page);
    await expect(page.getByRole("heading", { name: STORAGE_HEADING })).toHaveCount(0);
    await context.close();
  } finally {
    await new Promise(done => sibling.close(done));
    await browser.close();
  }
});

test("Chromium: a full origin is reported before boot and a saved computer is deleted only after confirmation", async ({ page, context, browserName, baseURL }) => {
  test.skip(browserName !== "chromium", "the DevTools quota override is Chromium-only");
  const origin = new URL(baseURL!).origin;
  await page.goto("/trap-signal-test.html");
  const computer = await page.evaluate(async storeUrl => {
    const { BrowserComputerStore } = await import(storeUrl);
    const image = new Uint8Array(3 << 20);
    for (let offset = 0; offset < image.length; offset += 65536) crypto.getRandomValues(image.subarray(offset, offset + 65536));
    const descriptor = { version: 1, id: "local-vfs", title: "Local image", base: "kandelo:shell@local",
      runtime: { arch: "wasm32", kernel: "kernel@local", features: [] }, packages: [],
      mounts: [{ path: "/", source: "image", ref: "kandelo:local-vfs" }],
      boot: { argv: ["/bin/login"], cwd: "/root", env: {} } };
    const record = await new BrowserComputerStore().create(descriptor, "saved", null, "Quota test computer", new File([image], "image.vfs"));
    return { id: record.id as string, usage: (await navigator.storage.estimate()).usage ?? 0 };
  }, storeUrl);
  const cdp = await context.newCDPSession(page);
  // Leave less room than the 1 MiB write probe needs.
  await cdp.send("Storage.overrideQuotaForOrigin", { origin, quotaSize: computer.usage + 256 * 1024 });

  await page.goto("/");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Storage for this site is full", { timeout: 60_000 });
  await expect(page.getByText(/1\.0 MiB test write was refused: QuotaExceededError/)).toBeVisible();
  await expect(page.getByText(`${origin} has its own space`, { exact: false })).toBeVisible();
  const list = page.getByRole("list", { name: "Kandelo storage at this address" });
  const row = list.getByRole("listitem").filter({ hasText: "Quota test computer" });
  await expect(row).toContainText("Kept computer");
  await expect(row).toContainText("3.0 MiB");

  await row.getByRole("button", { name: "Delete Quota test computer" }).click();
  const dialog = page.getByRole("dialog", { name: "Delete Quota test computer?" });
  await expect(dialog).toContainText("permanently removes this computer and every file saved in it");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(row).toBeVisible();

  await row.getByRole("button", { name: "Delete Quota test computer" }).click();
  await dialog.getByRole("button", { name: "Delete Quota test computer" }).click();
  await expect(page.getByRole("status")).toContainText("Freed about 3.0 MiB");
  await expect(row).toHaveCount(0);
  const remaining = await page.evaluate(async storeUrl => {
    const { BrowserComputerStore } = await import(storeUrl);
    return (await new BrowserComputerStore().list()).map((stored: { id: string }) => stored.id);
  }, storeUrl);
  expect(remaining).not.toContain(computer.id);

  await page.getByRole("button", { name: "Try again" }).click();
  await controlled(page);
  await expect(page.getByRole("heading", { name: STORAGE_HEADING })).toHaveCount(0);
});

test("WebKit: private storage that refuses the origin private file system is named", async ({ page, browserName }) => {
  test.skip(browserName !== "webkit", "WebKit's ephemeral storage refuses navigator.storage.getDirectory()");
  // Playwright's default WebKit context uses WebKit's ephemeral data store,
  // the storage Safari uses for private windows.
  await page.goto("/");
  await expect(page.getByText("LiveKernelHost setup failed")).toBeVisible({ timeout: 60_000 });
  await expect(page.getByRole("alert").first()).toContainText("navigator.storage.getDirectory");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("This window cannot store Kandelo computers");
  await expect(page.getByText(/navigator\.storage\.getDirectory\(\) failed: UnknownError/)).toBeVisible();
  await expect(page.getByText(/cannot tell whether this is a private window/)).toBeVisible();
});
