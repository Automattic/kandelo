import { readFile, writeFile } from "node:fs/promises";
import { zstdCompressSync } from "node:zlib";
import { expect, type Page } from "../playwright-test";
import { currentComputerMetadata } from "./support/computer-library";
import { appUrl } from "./support/kandelo-computer";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";

async function waitForShell(page: Page): Promise<void> {
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "running", { timeout: 120_000 });
  await expect(page.locator(".xterm-rows").first()).toContainText(/maker@[^:\s]+:[^\r\n]*\$ ?/, { timeout: 45_000 });
}

for (const input of [
  { method: "file picker", filename: "round-trip.kandelo-disk" },
  { method: "drop", filename: "round-trip.vfs.zst" },
]) {
  test(`boots a compressed export via ${input.method} and reopens it on reload`, async ({ page }, testInfo) => {
    test.setTimeout(300_000);
    await page.addInitScript(() => Object.defineProperty(window, "showSaveFilePicker", { value: undefined, configurable: true }));
    await page.goto(appUrl("/"));
    await waitForShell(page);
    const originalUrl = page.url();
    await runTerminalCommand(page, "printf 'exported contents' > /home/projects/import-check.txt; printf 'VFS_IMPORT_READY\\n'", "VFS_IMPORT_READY");

    await page.getByRole("button", { name: "More", exact: true }).click();
    const exportActions = page.getByRole("group", { name: "Export", exact: true });
    await expect(exportActions.getByRole("button", { name: "Export files…", exact: true })).toBeEnabled();
    await exportActions.getByRole("button", { name: "Export disk image…", exact: true }).click();
    const exportDialog = page.getByRole("dialog", { name: "Export disk image", exact: true });
    const save = exportDialog.getByRole("button", { name: "Save image", exact: true });
    await expect(save).toBeEnabled({ timeout: 120_000 });
    const downloading = page.waitForEvent("download");
    await save.click();
    const download = await downloading;
    expect(download.suggestedFilename()).toMatch(/\.kandelo-disk$/);
    const filePath = testInfo.outputPath(input.filename);
    await writeFile(filePath, zstdCompressSync(await readFile(await download.path())));
    await expect(exportDialog).toBeHidden();

    await page.getByRole("button", { name: "Library", exact: true }).click();
    await page.getByRole("button", { name: "+ New computer", exact: true }).click();
    await page.getByRole("button", { name: "Import disk image…", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Import disk image", exact: true });
    const dropTarget = dialog.getByRole("button", { name: "Drop a disk image here or choose a file", exact: true });
    const boot = dialog.getByRole("button", { name: "Import and boot", exact: true });

    if (input.method === "drop") {
      await dropTarget.drop({ files: filePath });
    } else {
      const choosing = page.waitForEvent("filechooser");
      await dropTarget.click();
      await (await choosing).setFiles(filePath);
    }
    await expect(dialog.getByText(input.filename, { exact: true })).toBeVisible();
    await boot.click();
    await expect(dialog).toBeHidden({ timeout: 120_000 });
    expect(page.url()).not.toBe(originalUrl);
    expect(new URL(page.url()).searchParams.has("vfs")).toBe(false);
    await waitForShell(page);

    const command = "test \"$(cat /home/projects/import-check.txt)\" = 'exported contents' && printf 'VFS_IMPORT_BOOTED\\n'";
    expect((await runTerminalCommand(page, command, "VFS_IMPORT_BOOTED")).exitCode).toBe(0);
    const importedUrl = page.url();
    await page.reload();
    await waitForShell(page);
    expect(page.url()).toBe(importedUrl);
    expect((await runTerminalCommand(page, command, "VFS_IMPORT_BOOTED")).exitCode).toBe(0);
  });
}

test("imports an image URL into a new computer", async ({ page }) => {
  test.setTimeout(240_000);
  await page.goto(appUrl("/"));
  const status = page.locator(".kdock-status-text");
  await expect(status).toHaveAttribute("data-status", "running", { timeout: 120_000 });
  const original = await currentComputerMetadata(page);
  const imageUrl = original.descriptor.mounts.find(mount => mount.path === "/")?.ref;
  expect(imageUrl).toMatch(/^https?:\/\//);

  await page.getByRole("button", { name: "Library", exact: true }).click();
  await page.getByRole("button", { name: "+ New computer", exact: true }).click();
  await page.getByRole("button", { name: "Import disk image…", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Import disk image", exact: true });
  const url = dialog.getByLabel("Or enter a disk image URL");
  const boot = dialog.getByRole("button", { name: "Import and boot", exact: true });
  await url.fill("ftp://example.com/computer.vfs");
  await boot.click();
  await expect(dialog.getByRole("alert")).toContainText("HTTP or HTTPS image URL");
  expect((await currentComputerMetadata(page)).id).toBe(original.id);

  await url.fill(imageUrl!);
  await boot.click();
  await expect(dialog).toBeHidden({ timeout: 120_000 });
  await expect(status).toHaveAttribute("data-status", "running", { timeout: 120_000 });
  const imported = await currentComputerMetadata(page);
  expect(imported.id).not.toBe(original.id);
  expect(imported.descriptor.mounts.find(mount => mount.path === "/")?.ref).toBe(imageUrl);
});
