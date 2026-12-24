/**
 * A Library computer's first start makes its disk. One that stops part-way
 * must leave nothing in the way of the next, and a finished one must be kept.
 */
import { existsSync } from "node:fs";
import { resolve } from "node:path";
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { runTerminalCommand } from "./support/terminal-command";

test.skip(!existsSync(resolve(import.meta.dirname, "../../../local-binaries/partial/partial.json")),
  "no partial image is built in this worktree");
test.use({ actionTimeout: 30_000 });

const IMAGE = "/?vfs=%2F%40kandelo-partial%2Fimage.kandelo-disk&profile=shell";

async function running(page: Page) {
  const status = page.locator(".kdock-status-text");
  await expect(status).toHaveAttribute("data-status", /^(running|error)$/, { timeout: 120_000 });
  if (await status.getAttribute("data-status") === "error") throw new Error(await page.locator("body").innerText());
  await expect.poll(() => page.locator(".xterm-rows").first().textContent(), { timeout: 60_000 })
    .toMatch(/maker@[^:\s]+:[^\r\n]*\$ ?/);
}

/** Every computer's files, without the computer's name in them. */
function savedFiles(page: Page): Promise<string[][]> {
  return page.evaluate(async () => {
    const root = await navigator.storage.getDirectory();
    const computers = await (await root.getDirectoryHandle("kandelo")).getDirectoryHandle("computers");
    const saved: string[][] = [];
    for await (const [id, computer] of computers.entries()) {
      if (computer.kind !== "directory") continue;
      const files = await (computer as FileSystemDirectoryHandle).getDirectoryHandle("filesystem").catch(() => null);
      if (files === null) continue;
      saved.push((await Array.fromAsync(files.keys())).map(name => name.replaceAll(id, "ID")).sort());
    }
    return saved;
  });
}

type Stop = "after the image is moved" | "before the record" | "after the record" | "no space for the record";

/** Stop the first start of this page at one place, once. */
async function stopFirstStart(page: Page, stop: Stop) {
  await page.addInitScript(stop => {
    if (sessionStorage.getItem("first-start-stopped") !== null) return;
    const reached = () => sessionStorage.setItem("first-start-stopped", stop);
    const forever = () => { reached(); return new Promise<never>(() => {}); };
    const isRecord = (name: string) => name.endsWith(".disk.json");
    const file = FileSystemFileHandle.prototype as any;
    const { move, createWritable } = file;
    if (stop === "after the image is moved") {
      file.move = async function (...target: unknown[]) { await move.apply(this, target); return forever(); };
      return;
    }
    file.createWritable = async function (...options: unknown[]) {
      if (!isRecord(this.name)) return createWritable.apply(this, options);
      if (stop === "before the record") return forever();
      if (stop === "no space for the record") {
        reached();
        throw new DOMException("The quota has been exceeded.", "QuotaExceededError");
      }
      const writer = await createWritable.apply(this, options);
      const close = writer.close.bind(writer);
      writer.close = async () => { await close(); return forever(); };
      return writer;
    };
  }, stop);
}

for (const stop of ["after the image is moved", "before the record", "after the record", "no space for the record"] as const) {
  test(`a first start that stops ${stop} starts again`, async ({ page }) => {
    test.setTimeout(300_000);
    await stopFirstStart(page, stop);
    await page.goto(IMAGE);
    await expect.poll(() => page.evaluate(() => sessionStorage.getItem("first-start-stopped")), { timeout: 120_000 }).toBe(stop);
    if (stop === "no space for the record") {
      await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "error", { timeout: 60_000 });
      await expect(page.locator("body")).toContainText("quota has been exceeded");
    }
    const [unfinished] = await savedFiles(page);
    expect(unfinished).toContain("computer-ID.g0.volume");

    await page.reload();
    await running(page);
    await runTerminalCommand(page, "echo kept > ~/note; sync; printf 'SAVED\\n'", "SAVED");
    const files = await savedFiles(page);
    expect(files).toHaveLength(1);
    // One disk and its record. There is no copy of the image.
    expect(files[0]).toEqual(expect.arrayContaining(["computer-ID.disk.json", "computer-ID.g0.volume", "computer-ID.g0.volume-redo"]));
    expect(files[0]!.filter(name => /\.base|^source-|\.journal$/.test(name))).toEqual([]);

    await page.reload();
    await running(page);
    await runTerminalCommand(page, "test \"$(cat ~/note)\" = kept && printf 'KEPT\\n'", "KEPT");
  });
}

test("the Library starts a computer again whose first start stopped", async ({ page }) => {
  test.setTimeout(300_000);
  await stopFirstStart(page, "no space for the record");
  await page.goto(IMAGE);
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "error", { timeout: 120_000 });
  const unfinished = new URL(page.url()).searchParams.get("computer");
  expect(unfinished).toMatch(/^[0-9a-f-]{36}$/);

  // Another computer, which starts.
  await page.goto(IMAGE);
  await running(page);
  expect(new URL(page.url()).searchParams.get("computer")).not.toBe(unfinished);
  await page.getByRole("button", { name: "Library", exact: true }).click();
  const entry = page.locator(`[data-computer-id="${unfinished}"]`);
  await entry.getByRole("button", { name: "Options", exact: true }).click();
  await expect(page.locator("body")).toContainText("has not finished its first start. Open it first.");
  await entry.getByRole("button", { name: "Open", exact: true }).click();
  await expect.poll(() => new URL(page.url()).searchParams.get("computer"), { timeout: 60_000 }).toBe(unfinished);
  await running(page);
  await runTerminalCommand(page, "printf 'STARTED\\n'", "STARTED");
});

for (const loss of ["missing", "empty", "damaged"] as const) {
  test(`a computer that has started keeps its files when its record is ${loss}`, async ({ page }) => {
    test.setTimeout(300_000);
    await page.goto(IMAGE);
    await running(page);
    await runTerminalCommand(page, "echo kept > ~/note; sync; printf 'SAVED\\n'", "SAVED");
    const url = page.url();
    await page.goto("/trap-signal-test.html");
    const record = await page.evaluate(async ({ id, loss }) => {
      let directory = await navigator.storage.getDirectory();
      for (const name of ["kandelo", "computers", id, "filesystem"]) directory = await directory.getDirectoryHandle(name);
      const name = `computer-${id}.disk.json`;
      const text = await (await (await directory.getFileHandle(name)).getFile()).text();
      if (loss === "missing") await directory.removeEntry(name);
      else {
        const writer = await (await directory.getFileHandle(name)).createWritable();
        await writer.write(loss === "empty" ? "" : text.slice(1));
        await writer.close();
      }
      return { directory: ["kandelo", "computers", id, "filesystem"], name, text };
    }, { id: new URL(url).searchParams.get("computer")!, loss });
    await page.goto(url);
    await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "error", { timeout: 60_000 });
    await expect(page.locator("body")).toContainText(/refusing to (reset it|replace its files)/);

    // Nothing was removed: with its record back, the computer opens.
    await page.goto("/trap-signal-test.html");
    await page.evaluate(async ({ directory: path, name, text }) => {
      let directory = await navigator.storage.getDirectory();
      for (const part of path) directory = await directory.getDirectoryHandle(part);
      const writer = await (await directory.getFileHandle(name, { create: true })).createWritable();
      await writer.write(text);
      await writer.close();
    }, record);
    await page.goto(url);
    await running(page);
    await runTerminalCommand(page, "test \"$(cat ~/note)\" = kept && printf 'KEPT\\n'", "KEPT");
  });
}
