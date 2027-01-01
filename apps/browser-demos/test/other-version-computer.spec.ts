import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { unzipSync } from "fflate";
import { expect } from "../playwright-test";
import { confirmKeepComputer } from "./support/computer-library";
import { test } from "./support/persistent-page";
import { ABI_VERSION } from "../../../host/src/generated/abi";
import { programOfAbi } from "../../../host/test/support/program-of-abi";
import { buildImage } from "../../../host/test/support/shared-library-computer";

// A computer whose programs were built for another version of Kandelo: a saved
// one after an update. The kernel refuses its first program. The page then says
// so, and its files can still be exported.
const directory = resolve(import.meta.dirname, "../../../.scratch");
let scratch: string;
test.beforeAll(() => { mkdirSync(directory, { recursive: true }); scratch = mkdtempSync(join(directory, "other-version-")); });
test.afterAll(() => rmSync(scratch, { recursive: true, force: true }));

const json = (value: unknown) => new TextEncoder().encode(JSON.stringify(value));

for (const [name, init] of [["shell", undefined], ["init", { program: "/bin/old", uid: 0, gid: 0, cwd: "/home" }]] as const) {
  test(`a computer whose ${name} is of another version says so and gives its files back`, async ({ page, baseURL }, testInfo) => {
    test.setTimeout(180_000);
    const image = join(scratch, `${name}.kandelo-disk`);
    writeFileSync(image, await buildImage({
      "/bin/old": programOfAbi(ABI_VERSION - 1),
      "/home/letter.txt": new TextEncoder().encode("dear reader\n"),
      "/etc/kandelo/demo.json": json({
        version: 1, defaultProfile: "old",
        profiles: { old: { identity: { title: "Old computer", summary: "Of another version", accent: "#123456", glyph: "sh" }, init } },
      }),
      "/etc/kandelo/experimental-terminal-session.json": json({
        kind: "kandelo-experimental-terminal-session", version: 1,
        initial: { path: "/bin/old", argv: ["old"], uid: 0, gid: 0 },
      }),
    }));
    await page.addInitScript(() => Object.defineProperty(window, "showSaveFilePicker", { value: undefined, configurable: true }));
    const url = new URL("/", baseURL);
    url.searchParams.set("vfs", new URL(`/@fs${image}`, baseURL).href);
    await page.goto(url.href);
    const notice = page.getByRole("alert").filter({ hasText: "This computer was made with another version of Kandelo" });
    await expect(notice).toBeVisible({ timeout: 120_000 });
    await expect(notice).toContainText("Its programs cannot run in this version.");
    await expect(page.getByText("attachPty failed")).toHaveCount(0);
    await expect(page.locator(".kdock-status-text")).toHaveText(/^Files only/);
    await expect(page.getByRole("button", { name: /^Current computer: .*, Files only$/ })).toBeVisible();
    await expect(page.locator(".kmprogress-overlay")).toBeHidden();
    await notice.getByRole("button", { name: "Export files…", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Export files", exact: true });
    // The disk says that the letter came with the image, without that image.
    await expect(dialog.getByRole("radio", { name: "Added and changed files", exact: true })).toBeChecked();
    await dialog.getByRole("button", { name: "home/", exact: true }).click();
    const changes = page.waitForEvent("download");
    await dialog.getByRole("button", { name: "Download ZIP", exact: true }).click();
    expect((await changes).suggestedFilename()).toBe("home-changes.zip");
    await expect(dialog.getByRole("status")).toContainText("0 files and symbolic links exported. 1 unchanged file omitted.");
    await dialog.getByRole("radio", { name: "All files", exact: true }).check();
    const download = page.waitForEvent("download");
    await dialog.getByRole("button", { name: "Download ZIP", exact: true }).click();
    const files = unzipSync(await readFile((await (await download).path())!));
    expect(new TextDecoder().decode(files["letter.txt"])).toBe("dear reader\n");
    await page.keyboard.press("Escape");
    await notice.getByRole("button", { name: "Open Library", exact: true }).click();
    await expect(page.getByRole("button", { name: "+ New computer", exact: true })).toBeVisible();
    await page.getByRole("button", { name: "Keep this computer", exact: true }).first().click();
    await confirmKeepComputer(page);
    await expect(page.getByText("Saved on this device", { exact: true })).toBeVisible();
    await page.reload();
    await expect(notice).toContainText("Your files are safe on this device.", { timeout: 120_000 });
    await expect(page.locator(".kmprogress-overlay")).toBeHidden();
    if (testInfo.project.name === "chromium") await page.screenshot({ path: resolve(import.meta.dirname, `../../../.context/other-version-${name}.png`) });
  });
}
