/**
 * A Library computer's first start makes its disk. One that stops part-way
 * must leave nothing in the way of the next, and a finished one must be kept.
 */
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect, type Page } from "../playwright-test";
import { test } from "./support/persistent-page";
import { imageActivationRecord } from "./support/image-activation-record";
import { runTerminalCommand } from "./support/terminal-command";

const manifestPath = resolve(import.meta.dirname, "../../../local-binaries/partial/partial.json");
const manifest = existsSync(manifestPath) ? JSON.parse(readFileSync(manifestPath, "utf8")) as { image: string } : null;

test.skip(manifest?.image !== "shell", "requires a partial shell image (./run.sh partial shell)");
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

type Stop = "after the image is moved" | "with an error after the image is moved" | "before the computer is marked";

/** Stop the first start of this page at one place, once. */
async function stopFirstStart(page: Page, stop: Stop) {
  await page.addInitScript(stop => {
    if (sessionStorage.getItem("first-start-stopped") !== null) return;
    const reached = () => sessionStorage.setItem("first-start-stopped", stop);
    const forever = () => { reached(); return new Promise<never>(() => {}); };
    if (stop === "before the computer is marked") {
      const directory = FileSystemDirectoryHandle.prototype;
      const { removeEntry } = directory;
      directory.removeEntry = function (name, options) {
        return name === "provisioning" ? forever() : removeEntry.call(this, name, options);
      };
      return;
    }
    const file = FileSystemFileHandle.prototype as any;
    const { move } = file;
    file.move = async function (...target: unknown[]) {
      await move.apply(this, target);
      if (stop === "after the image is moved") return forever();
      reached();
      throw new Error("the move was interrupted");
    };
  }, stop);
}

const stopped = (page: Page, stop: Stop) =>
  expect.poll(() => page.evaluate(() => sessionStorage.getItem("first-start-stopped")), { timeout: 120_000 }).toBe(stop);

/** Change a stopped computer's directory, from a page on which nothing runs. */
async function inStorage<Argument>(
  page: Page, url: string,
  change: (input: { computer: FileSystemDirectoryHandle; id: string; argument: Argument }) => Promise<void>, argument: Argument,
) {
  await page.goto("/trap-signal-test.html");
  await page.evaluate(async ({ id, change, argument }) => {
    let computer = await navigator.storage.getDirectory();
    for (const name of ["kandelo", "computers", id]) computer = await computer.getDirectoryHandle(name);
    await (0, eval)(`(${change})`)({ computer, id, argument });
  }, { id: new URL(url).searchParams.get("computer")!, change: change.toString(), argument });
}

/** Count what the page asks for the image's bytes. */
function countDownloads(page: Page) {
  let downloads = 0;
  page.context().on("request", request => { if (new URL(request.url()).pathname === "/@kandelo-partial/image.kandelo-disk") downloads++; });
  return () => downloads;
}

const DISK = ["computer-ID.activation0", "computer-ID.activation1", "computer-ID.g0.volume", "computer-ID.g0.volume-redo", "computer-ID.g0.volume-seal"];

async function keepsFiles(page: Page) {
  await runTerminalCommand(page, "echo kept > ~/note; sync; printf 'SAVED\\n'", "SAVED");
  await page.reload();
  await running(page);
  await runTerminalCommand(page, "test \"$(cat ~/note)\" = kept && printf 'KEPT\\n'", "KEPT");
}

for (const stop of ["after the image is moved", "during the install"] as const) {
  test(`a first start that stops ${stop} starts again`, async ({ page }) => {
    test.setTimeout(300_000);
    const at: Stop = stop === "during the install" ? "before the computer is marked" : stop;
    await stopFirstStart(page, at);
    await page.goto(IMAGE);
    await stopped(page, at);
    const url = page.url();
    if (stop === "during the install") {
      // The install's last step names the new disk in both control files.
      // Until then they name the image, and the disk's files are all there.
      await page.goto("/trap-signal-test.html");
      const finished = await page.evaluate(async id => {
        let directory = await navigator.storage.getDirectory();
        for (const name of ["kandelo", "computers", id, "filesystem"]) directory = await directory.getDirectoryHandle(name);
        const control = await directory.getFileHandle(`computer-${id}.activation0`);
        return Array.from(new Uint8Array(await (await control.getFile()).arrayBuffer()));
      }, new URL(url).searchParams.get("computer")!);
      const image = imageActivationRecord(Uint8Array.from(finished.slice(32, 64)));
      await inStorage(page, url, async ({ computer, id, argument }) => {
        const disk = await computer.getDirectoryHandle("filesystem");
        for (const control of ["activation0", "activation1"]) {
          const writer = await (await disk.getFileHandle(`computer-${id}.${control}`)).createWritable();
          await writer.write(new Uint8Array(argument));
          await writer.close();
        }
      }, Array.from(image));
    }
    expect((await savedFiles(page))[0]).toEqual(stop === "during the install" ? DISK : ["computer-ID.g0.volume"]);

    const downloads = countDownloads(page);
    await page.goto(url);
    await running(page);
    expect(downloads()).toBeGreaterThan(0);
    // One disk. There is no copy of the image, and no record of the page's.
    expect(await savedFiles(page)).toEqual([DISK]);
    await keepsFiles(page);
  });
}

test("a disk that is installed is opened, although the page never said so", async ({ page }) => {
  test.setTimeout(300_000);
  await stopFirstStart(page, "before the computer is marked");
  await page.goto(IMAGE);
  await stopped(page, "before the computer is marked");
  expect(await savedFiles(page)).toEqual([DISK]);
  const downloads = countDownloads(page);
  await page.reload();
  await running(page);
  expect(downloads()).toBe(0);
  await keepsFiles(page);
  expect(downloads()).toBe(0);
});

test("the Library starts a computer again whose first start stopped", async ({ page }) => {
  test.setTimeout(300_000);
  const stop = "with an error after the image is moved";
  await stopFirstStart(page, stop);
  await page.goto(IMAGE);
  await stopped(page, stop);
  await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "error", { timeout: 60_000 });
  await expect(page.locator("body")).toContainText("the move was interrupted");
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

/** What the page keeps beside a disk decides nothing about the disk. */
const besideTheDisk = {
  "the mark that it started is gone": async ({ computer }) => {
    await computer.getDirectoryHandle("provisioning", { create: true });
  },
  "the addresses of its image's files are gone": async ({ computer }) => {
    const file = await computer.getFileHandle("computer.json");
    const { lazyAddresses, ...record } = JSON.parse(await (await file.getFile()).text());
    if (lazyAddresses === undefined) throw new Error("the computer has no addresses to lose");
    const writer = await file.createWritable();
    await writer.write(JSON.stringify(record));
    await writer.close();
  },
  "a damaged record from an earlier Kandelo is there": async ({ computer, id }) => {
    const disk = await computer.getDirectoryHandle("filesystem");
    const writer = await (await disk.getFileHandle(`computer-${id}.disk.json`, { create: true })).createWritable();
    await writer.write("{");
    await writer.close();
  },
} satisfies Record<string, (input: { computer: FileSystemDirectoryHandle; id: string; argument: null }) => Promise<void>>;

for (const [loss, change] of Object.entries(besideTheDisk)) {
  test(`a computer that has started keeps its files when ${loss}`, async ({ page }) => {
    test.setTimeout(300_000);
    await page.goto(IMAGE);
    await running(page);
    await runTerminalCommand(page, "echo kept > ~/note; sync; printf 'SAVED\\n'", "SAVED");
    const url = page.url();
    await inStorage(page, url, change, null);
    const downloads = countDownloads(page);
    await page.goto(url);
    await running(page);
    await runTerminalCommand(page, "test \"$(cat ~/note)\" = kept && printf 'KEPT\\n'", "KEPT");
    expect(downloads()).toBe(0);
  });
}

test("a computer whose disk is damaged or gone is an error, and never a new disk", async ({ page }) => {
  test.setTimeout(300_000);
  await page.goto(IMAGE);
  await running(page);
  await runTerminalCommand(page, "echo kept > ~/note; sync; printf 'SAVED\\n'", "SAVED");
  const url = page.url();
  const downloads = countDownloads(page);
  const refused = async (message: RegExp) => {
    await page.goto(url);
    await expect(page.locator(".kdock-status-text")).toHaveAttribute("data-status", "error", { timeout: 60_000 });
    await expect(page.locator("body")).toContainText(message);
  };
  const setAside = (argument: { names: string[]; back: boolean }) => inStorage(page, url, async ({ computer, id, argument }) => {
    const disk = await computer.getDirectoryHandle("filesystem");
    const aside = await computer.getDirectoryHandle("aside", { create: true });
    const [from, to] = argument.back ? [aside, disk] : [disk, aside];
    for (const name of argument.names) {
      const bytes = await (await from.getFileHandle(`computer-${id}.${name}`)).getFile();
      const writer = await (await to.getFileHandle(`computer-${id}.${name}`, { create: true })).createWritable();
      await writer.write(bytes);
      await writer.close();
      await from.removeEntry(`computer-${id}.${name}`);
    }
    // Without the mark, only the disk's own files can say that it was installed.
    if (!argument.back) await computer.getDirectoryHandle("provisioning", { create: true });
  }, argument);

  // Its control files are lost. The rest of the disk shows an install.
  const controls = ["activation0", "activation1"];
  await setAside({ names: controls, back: false });
  await refused(/generation/i);
  await setAside({ names: controls, back: true });
  await page.goto(url);
  await running(page);
  await runTerminalCommand(page, "test \"$(cat ~/note)\" = kept && printf 'KEPT\\n'", "KEPT");

  // The computer has started again, so it must have a disk.
  await inStorage(page, url, async ({ computer }) => {
    await computer.removeEntry("filesystem", { recursive: true });
  }, null);
  await refused(/saved filesystem is missing; refusing to reset it/);
  expect(downloads()).toBe(0);
});
