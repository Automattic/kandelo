/** Saved computers in real browser storage. `host/test/saved-computer.test.ts` has more, on Node.js. */
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../../../host/src/shared/binary-resolver";
import { persistenceOverwriteProgramPath } from "../../../host/test/fixtures/persistence-overwrite-program";
import { expect, type Page } from "../playwright-test";
import { opfsTest as test } from "./support/opfs-page";

type Tools = typeof import("./fixtures/saved-computer-page");
const tools = `/@fs${resolve(import.meta.dirname, "fixtures/saved-computer-page.ts")}`;
const leases = `/@fs${resolve(import.meta.dirname, "../../../host/src/owner/browser/persistence-computer-lease.ts")}`;

async function open(page: Page): Promise<void> {
  const filesystem = KandeloImageFs.create();
  filesystem.mkdir("/bin", 0o755);
  filesystem.writeFile("/bin/persistence-overwrite", new Uint8Array(readFileSync(persistenceOverwriteProgramPath)), 0o755);
  filesystem.writeFile("/state", new TextEncoder().encode("abcdefgh"), 0o644);
  filesystem.writeFile("/snapshot-dense-base", new TextEncoder().encode("original"), 0o644);
  const image = Buffer.from(filesystem.exportImage());
  // The pages of one test share these, also after a reload.
  await page.context().route("**/saved-computer.kandelo-disk", route => route.fulfill({ body: image }));
  await page.context().route("**/saved-computer-kernel.wasm", route => route.fulfill({ body: readFileSync(resolveBinary("kernel.wasm")) }));
  await page.goto("/trap-signal-test.html");
}

test("keeps sparse, linked, renamed and special files across restarts", async ({ page }) => {
  test.setTimeout(240_000);
  await open(page);
  const results = await page.evaluate(async url => {
    const { guest, newComputer, use } = await import(url) as Tools;
    const name = await newComputer("files");
    const results: [string, number][] = [];
    for (const mode of [
      "resize", "verify-resize", "verify-zero", "rename-state", "verify-rename", "unlink-state", "verify-unlink",
      "create-file", "verify-created", "verify-created-shrunk", "verify-created-link", "create-symlink",
      "verify-symlink", "verify-symlink-moved", "create-tree", "verify-tree", "verify-tree-moved",
      "verify-tree-removed", "set-metadata", "verify-metadata", "replace-open", "verify-replacement", "create-fifo",
      "verify-fifo", "create-socket", "verify-socket",
    ]) results.push([mode, await use(name, kernel => guest(kernel, mode), { mustExist: mode !== "resize" })]);
    return results;
  }, tools);
  expect(results.filter(([, status]) => status !== 0)).toEqual([]);
});

for (const [mode, expected] of [["synced", "XYcdefgh"], ["unsynced", "abcdefgh"]] as const) {
  test(`opens after its page was closed with what was ${mode}`, async ({ page }) => {
    await open(page);
    const name = await page.evaluate(async ({ url, mode }) => {
      const { BrowserComputer, guest, newComputer, start } = await import(url) as Tools;
      const name = await newComputer("crash");
      const kernel = new BrowserComputer();
      await start(kernel, name);
      if (await guest(kernel, mode) !== 0) throw new Error("the guest failed");
      (globalThis as { running?: unknown }).running = kernel;
      return name;
    }, { url: tools, mode });
    await page.reload();
    expect(await page.evaluate(async ({ url, name }) => {
      const { text, use } = await import(url) as Tools;
      return use(name, async kernel => text(await kernel.readFileFromVfs("/state")), { mustExist: true });
    }, { url: tools, name })).toBe(expected);
  });
}

for (const guestMode of ["quota-write", "quota-mmap-fsync", "quota-mmap-fdatasync"]) {
  for (const fault of ["write", "partial", "flush"]) {
    test(`${guestMode} with a ${fault} fault says that the storage is full, and the disk opens again`, async ({ page }) => {
      await open(page);
      const name = await page.evaluate(async ({ url, guestMode, fault }) => {
        const { BrowserComputer, Events, guest, newComputer, start } = await import(url) as Tools;
        const name = await newComputer("quota");
        const events = new Events();
        const kernel = new BrowserComputer({ onHostDiagnostic: events.observe });
        await start(kernel, name, {}, { fault });
        const status = await guest(kernel, guestMode);
        if (status !== 0 || events.files("failed").length !== 1) throw new Error(`status ${status}, ${JSON.stringify(events.all)}`);
        (globalThis as { running?: unknown }).running = kernel;
        return name;
      }, { url: tools, guestMode, fault });
      await page.reload();
      const state = await page.evaluate(async ({ url, name }) => {
        const { text, use } = await import(url) as Tools;
        return use(name, async kernel => text(await kernel.readFileFromVfs("/state")), { mustExist: true });
      }, { url: tools, name });
      expect(["abcdefgh", "XYcdefgh"]).toContain(state);
    });
  }
}

for (const fault of ["disk", "image"]) {
  for (const close of [undefined, "refuse"] as const) {
    test(`a start that cannot read the ${fault} ${close ? "keeps the computer closed while a file is open" : "closes every file"}`, async ({ page }) => {
      await open(page);
      const result = await page.evaluate(async ({ url, fault, close }) => {
        const { BrowserComputer, Events, failure, newComputer, start, text, use, internals } = await import(url) as Tools;
        const name = await newComputer("failed");
        const events = new Events();
        const kernel = new BrowserComputer({ onHostDiagnostic: events.observe });
        const refusal = await failure(start(kernel, name, {}, { fault, close }));
        await kernel.destroy();
        let state: string | null = null;
        const retry = await failure(use(name, async second => { state = text(await second.readFileFromVfs("/state")); }));
        return { refusal, state, retry, unconfirmed: internals(kernel).hasUnconfirmedKernelQuiescence(),
          opened: events.files("opened"), closed: events.files("closed"), refused: events.files("close refused") };
      }, { url: tools, fault, close });
      expect(result.refusal).not.toBe("");
      expect(result.opened.length).toBeGreaterThan(0);
      expect([...result.closed, ...new Set(result.refused)].sort()).toEqual(result.opened);
      expect(result.unconfirmed).toBe(close === "refuse");
      if (close === "refuse") {
        expect(result.refused.length).toBeGreaterThan(0);
        expect(result.retry).toContain("already running");
      } else {
        expect(result).toMatchObject({ refused: [], retry: "", state: "abcdefgh" });
      }
    });
  }
}

for (const close of [undefined, "refuse"] as const) {
  test(`a shutdown waits for an export's file that is still opening${close ? ", and says when it does not close" : ""}`, async ({ page }) => {
    await open(page);
    const result = await page.evaluate(async ({ url, close }) => {
      const { BrowserComputer, Events, diskDirectory, failure, newComputer, start, text, use, internals } = await import(url) as Tools;
      const name = await newComputer("export");
      const target = await (await diskDirectory()).getFileHandle(`${name}.snapshot`, { create: true });
      const events = new Events();
      const kernel = new BrowserComputer({ onHostDiagnostic: events.observe });
      await start(kernel, name, {}, { fault: "snapshot", close });
      const exporting = failure(internals(kernel).exportRootfsImageToFile(target));
      await events.until("held");
      await kernel.destroy();
      let state: string | null = null;
      const retry = await failure(use(name, async second => { state = text(await second.readFileFromVfs("/state")); }));
      return { exported: await exporting, size: (await target.getFile()).size, state, retry,
        unconfirmed: internals(kernel).hasUnconfirmedKernelQuiescence(),
        opened: events.files("opened"), closed: events.files("closed"), refused: events.files("close refused") };
    }, { url: tools, close });
    expect(result.exported).not.toBe("");
    expect(result.size).toBe(0);
    expect([...result.closed, ...new Set(result.refused)].sort()).toEqual(result.opened);
    expect(result.unconfirmed).toBe(close === "refuse");
    if (close === "refuse") expect(result.retry).toContain("already running");
    else expect(result).toMatchObject({ retry: "", state: "abcdefgh" });
  });
}

test("stays locked after a shutdown that nobody confirmed, until the tab closes", async ({ page }) => {
  test.setTimeout(90_000);
  await open(page);
  const result = await page.evaluate(async ({ url, leases }) => {
    const { BrowserComputer, failure, newComputer, start, use, internals } = await import(url) as Tools;
    const { acquireBrowserPersistenceComputerLease } = await import(leases) as
      typeof import("../../../host/src/owner/browser/persistence-computer-lease");
    const name = await newComputer("locked");
    const lease = await acquireBrowserPersistenceComputerLease(name);
    const kernel = new BrowserComputer();
    await start(kernel, name, { savedComputer: { name, lock: lease } }, { fault: "destroy" });
    await kernel.destroy();
    return { name, unconfirmed: internals(kernel).hasUnconfirmedKernelQuiescence(), release: await failure(lease()),
      same: await failure(start(kernel, name)), other: await failure(use(name, async () => {})),
      disk: await failure(use(name, async () => {}, { savedComputer: { name, lock: `${name}-different` } })) };
  }, { url: tools, leases });
  expect(result).toMatchObject({ unconfirmed: true, release: expect.stringContaining("still owned by a kernel"),
    same: expect.stringContaining("already running"), other: expect.stringContaining("already running"),
    disk: expect.stringContaining("journal is already open") });
  const context = page.context();
  await page.close();
  const next = await context.newPage();
  await next.goto("/trap-signal-test.html");
  expect(await next.evaluate(async ({ url, name }) => {
    const { text, use } = await import(url) as Tools;
    return use(name, async kernel => text(await kernel.readFileFromVfs("/state")));
  }, { url: tools, name: result.name })).toBe("abcdefgh");
});

test("exports a file that boots without the computer", async ({ page }) => {
  test.setTimeout(120_000);
  await open(page);
  const result = await page.evaluate(async url => {
    const { BrowserComputer, diskDirectory, guest, newComputer, text, use, internals } = await import(url) as Tools;
    const name = await newComputer("snapshot");
    const file = await (await diskDirectory()).getFileHandle(`${name}.exported`, { create: true });
    const statuses = await use(name, async kernel => {
      const statuses = [];
      for (const mode of ["create-fifo", "create-socket", "snapshot-sparse", "snapshot-dense-reextend"]) statuses.push(await guest(kernel, mode));
      await kernel.writeFileToVfs("/created", new TextEncoder().encode("created"));
      return statuses;
    });
    const integrity = await use(name, kernel => internals(kernel).exportRootfsImageToFile(file), { mustExist: true });
    const kernelWasm = await (await fetch("/saved-computer-kernel.wasm")).arrayBuffer();
    const boot = async (withIntegrity: boolean) => {
      const kernel = new BrowserComputer({}, { memoryProfile: "constrained" });
      try {
        await kernel.start({ from: { file, integrity: withIntegrity ? integrity : undefined }, kernel: kernelWasm });
        const verified = [];
        for (const mode of ["verify-fifo", "verify-socket", "verify-snapshot-sparse", "verify-snapshot-dense-reextend"]) verified.push(await guest(kernel, mode));
        return { verified, created: text(await kernel.readFileFromVfs("/created")) };
      } catch (error) { return String(error); }
      finally { await kernel.destroy(); }
    };
    const size = (await file.getFile()).size;
    const booted = await boot(true);
    const writer = await file.createWritable({ keepExistingData: true });
    await writer.write({ type: "write", position: size - 1, data: new Uint8Array([255]) });
    await writer.close();
    return { statuses, size, length: integrity.length, booted, damaged: await boot(true) };
  }, tools);
  expect(result.statuses).toEqual([0, 0, 0, 0]);
  expect(result.length).toBe(result.size);
  expect(result.size).toBeLessThan(64 * 1024 * 1024);
  expect(result.booted).toEqual({ verified: [0, 0, 0, 0], created: "created" });
  expect(result.damaged).toContain("rootfs image is damaged");
});

test("from before KIFS v3 is refused, and its files stay", async ({ page }) => {
  await open(page);
  const result = await page.evaluate(async url => {
    const { diskDirectory, failure, newComputer, put, use } = await import(url) as Tools;
    const refusals = [];
    for (const files of [["journal"], ["g0.journal", "g0.index", "g0.seal"]]) {
      const name = await newComputer("older");
      for (const file of files) await put(`${name}.${file}`, "somebody's work");
      const refusal = await failure(use(name, async () => {}));
      const left: string[] = [];
      for await (const file of (await diskDirectory()).keys()) if (file.startsWith(name)) left.push(file.slice(name.length + 1));
      const contents = await (await (await (await diskDirectory()).getFileHandle(`${name}.${files[0]}`)).getFile()).text();
      refusals.push({ refusal, left: left.sort(), contents });
    }
    return refusals;
  }, tools);
  for (const { refusal, contents } of result) {
    expect(refusal).toContain("saved by an earlier version of Kandelo");
    expect(contents).toBe("somebody's work");
  }
  expect(result.map(({ left }) => left)).toEqual([["base", "journal"], ["base", "g0.index", "g0.journal", "g0.seal"]]);
});
