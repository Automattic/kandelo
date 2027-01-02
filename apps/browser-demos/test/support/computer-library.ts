import { expect, type Locator, type Page } from "../../playwright-test";
import { readFileSync, statSync } from "node:fs";
import { partialLibrarySelection } from "./partial-library-selection.ts";

/** The starting computers of the Library, without the partial image that a
 * worktree can have beside them (`./run.sh partial`). */
export const CANONICAL_IMAGES = '[data-image-id]:not([data-image-id^="partial-"])';

/** The dialog asking whether to keep a computer, with its warning already checked. */
export async function keepComputerDialog(page: Page): Promise<Locator> {
  const dialog = page.getByRole("dialog", { name: /^Keep “.*” on this device\?$/ });
  await expect(dialog.getByRole("note", { name: "Release compatibility warning" })).toBeVisible();
  return dialog;
}

export async function confirmKeepComputer(page: Page): Promise<void> {
  await (await keepComputerDialog(page)).getByRole("button", { name: "Keep on this device", exact: true }).click();
}

export async function configureNewComputer(page: Page, profileId: string, title?: string): Promise<void> {
  const partialManifest = process.env.KANDELO_TEST_PARTIAL_LIBRARY_MANIFEST;
  const readSmallFile = (file: string) => {
    if (statSync(file).size > 256 * 1024) throw new Error(`test Library input exceeds 256KiB: ${file}`);
    const text = readFileSync(file, "utf8");
    if (Buffer.byteLength(text) > 256 * 1024) throw new Error(`test Library input exceeds 256KiB: ${file}`);
    return text;
  };
  const preparedUrls = process.env.KANDELO_TEST_COMPUTER_URLS;
  const partial = partialManifest === undefined ? null : partialLibrarySelection(profileId, page.url(),
    readSmallFile(partialManifest), preparedUrls === undefined ? undefined : readSmallFile(preparedUrls));
  if (partial !== null) {
    // Prove the requested route serves this manifest before changing UI state;
    // a stale/missing partial must fail, never fall back to a canonical row.
    const image = await page.request.head(partial.imageUrl);
    await expect(image).toBeOK();
    expect(image.status()).toBe(200);
    expect(image.headers()["x-kandelo-partial-image-sha256"]).toBe(partial.sha256);
    expect(image.headers()["content-length"]).toBe(String(partial.bytes));
    expect(image.headers()["cache-control"]).toMatch(/(?:^|,)\s*no-store(?:\s|,|$)/);
  }
  // Display clicks can capture the browser pointer. Follow the shipped
  // Escape-to-release interaction before using controls outside the guest.
  if (await page.evaluate(() => document.pointerLockElement !== null)) {
    await page.keyboard.press("Escape");
    await expect.poll(() => page.evaluate(() => document.pointerLockElement === null))
      .toBe(true);
  }
  await page.getByRole("button", { name: "Library", exact: true }).click();
  await page.getByRole("button", { name: "+ New computer", exact: true }).click();
  await page.getByRole("searchbox", { name: "Find starting computers" }).fill(profileId);
  // Canonical remains the default. Partial runs require the explicit
  // manifest+prepared-URL opt-in above and select only that exact row.
  const image = page.locator(partial === null
    ? CANONICAL_IMAGES
    : `[data-image-id="${partial.imageId}"]`);
  await expect(image).toHaveCount(1);
  await image.getByRole("button").click();
  await page.getByRole("combobox", { name: "Boot profile", exact: true }).selectOption(profileId);
  if (title) await page.getByLabel("Computer name", { exact: true }).fill(title);
}

export async function currentComputerMetadata(page: Page): Promise<{ id: string; title: string; storageFormat: string; retention: "saved" | "temporary"; expiresAt: number | null; profileId: string | null; filesystemProfileId?: string | null; descriptor: { mounts: { path: string; ref?: string }[] } }> {
  return page.evaluate(() => navigator.locks.request("kandelo-computer-library", async () => {
    const id = new URL(location.href).searchParams.get("computer");
    if (!id) throw new Error("Expected a managed computer URL");
    const root = await navigator.storage.getDirectory();
    const directory = await (await (await root.getDirectoryHandle("kandelo")).getDirectoryHandle("computers")).getDirectoryHandle(id);
    return JSON.parse(await (await (await directory.getFileHandle("computer.json")).getFile()).text());
  }));
}

export async function bootStoredComputer(page: Page, id: string, profileId?: string): Promise<void> {
  const entry = page.locator(`[data-computer-id="${id}"]`);
  if (profileId) {
    await entry.getByRole("button", { name: "Options", exact: true }).click();
    const options = page.getByRole("dialog", { name: "Boot options", exact: true });
    await options.getByRole("combobox", { name: "Boot profile", exact: true }).selectOption(profileId);
    await options.getByRole("button", { name: "Save and Boot", exact: true }).click();
    await expect(options).toHaveCount(0, { timeout: 240_000 });
  } else {
    await entry.getByRole("button", { name: /^(Open|Restart)$/ }).click();
  }
}
