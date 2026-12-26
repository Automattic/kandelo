import { createHash } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { zstdCompressSync } from "node:zlib";
import { expect, test, type BrowserType, type Page, type TestInfo } from "../playwright-test";
import { browserProfileLaunchOptions } from "../playwright-storage";
import { routeCurrentImageModules } from "./support/current-image-module";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { persistenceOverwriteProgramPath } from "../../../host/test/fixtures/persistence-overwrite-program";

const repoRoot = resolve(fileURLToPath(new URL(".", import.meta.url)), "../../..");
const imageModulePath = [
  resolve(repoRoot, "local-binaries/kandelo_image_module32.wasm"),
  resolve(repoRoot, "target/wasm32-unknown-unknown/release/kandelo_image_module.wasm"),
].find((path) => existsSync(path) && WebAssembly.Module.imports(new WebAssembly.Module(readFileSync(path))).length === 0) ?? null;
const programPath = existsSync(persistenceOverwriteProgramPath) ? persistenceOverwriteProgramPath : null;
const composerPath = resolve(repoRoot, "apps/browser-demos/pages/kandelo/kernel-host/image-composer-client.ts");
const sourceStagePath = resolve(repoRoot, "apps/browser-demos/pages/kandelo/kernel-host/opfs-source-image.ts");
const pagesLoaderPath = resolve(repoRoot, "apps/browser-demos/pages/kandelo/kernel-host/pages-vfs-product-loader.ts");

test.skip(imageModulePath === null || programPath === null, "image writer and guest fixture are required");

async function imageWithState(state: string, largeFileBytes = 0): Promise<Uint8Array> {
  const filesystem = KandeloImageFs.create(new Uint8Array(readFileSync(imageModulePath!)));
  filesystem.setImageCapacity(largeFileBytes > 0
    ? Math.max(96 * 1024 * 1024, largeFileBytes + 64 * 1024 * 1024)
    : 64 * 1024 * 1024);
  filesystem.mkdir("/etc", 0o755);
  filesystem.mkdir("/etc/kandelo", 0o755);
  filesystem.mkdir("/bin", 0o755);
  filesystem.writeFile("/state", new TextEncoder().encode(state), 0o644);
  if (largeFileBytes > 0) filesystem.writeFile("/large", new Uint8Array(largeFileBytes), 0o644);
  filesystem.writeFile("/bin/persistence-overwrite", new Uint8Array(readFileSync(programPath!)), 0o755);
  filesystem.writeFile("/etc/kandelo/demo.json", new TextEncoder().encode(JSON.stringify({
    version: 1,
    defaultProfile: "probe",
    profiles: { probe: { identity: { title: "Persistence probe", summary: "Fixed-size overwrite test", accent: "#123456", glyph: "sh" } } },
  })), 0o644);
  filesystem.writeFile("/etc/kandelo/experimental-terminal-session.json", new TextEncoder().encode(JSON.stringify({
    kind: "kandelo-experimental-terminal-session",
    version: 1,
    initial: { path: "/bin/persistence-overwrite", argv: ["persistence-overwrite"], uid: 0, gid: 0 },
  })), 0o644);
  return filesystem.saveImage();
}

async function withOpfsPage<Result>(
  playwright: { chromium: BrowserType; firefox: BrowserType; webkit: BrowserType },
  browserName: "chromium" | "firefox" | "webkit",
  baseURL: string,
  testInfo: TestInfo,
  run: (page: Page) => Promise<Result>,
): Promise<Result> {
  const projectUse = testInfo.project.use;
  const userDataDir = mkdtempSync(join(tmpdir(), "kandelo-composer-opfs-"));
  const context = await playwright[browserName].launchPersistentContext(userDataDir, {
    channel: projectUse.channel,
    proxy: projectUse.proxy,
    extraHTTPHeaders: projectUse.extraHTTPHeaders,
    ...browserProfileLaunchOptions(browserName, userDataDir, projectUse.launchOptions),
  });
  try {
    await routeCurrentImageModules(context);
    const page = context.pages()[0] ?? await context.newPage();
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    return await run(page);
  } finally {
    await context.close();
    rmSync(userDataDir, { recursive: true, force: true });
  }
}

test("composer keeps an image with no terminal session and refuses its shell command", async ({ page, baseURL }) => {
  const image = async (init?: { shellCommand: string }) => {
    const filesystem = KandeloImageFs.create(new Uint8Array(readFileSync(imageModulePath!)));
    filesystem.mkdir("/etc", 0o755);
    filesystem.mkdir("/etc/kandelo", 0o755);
    filesystem.writeFile("/etc/kandelo/demo.json", new TextEncoder().encode(JSON.stringify({
      version: 1,
      defaultProfile: "foo",
      profiles: { foo: { identity: { title: "foo", summary: "bar", accent: "#123456", glyph: "sh" }, init } },
    })), 0o644);
    return Array.from(await filesystem.saveImage());
  };
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async ({ composerUrl, plain, command }) => {
    const { composeImageInWorker } = await import(composerUrl);
    const compose = (imageBytes: number[]) =>
      composeImageInWorker({
        imageBytes: new Uint8Array(imageBytes),
        maxVfsByteLength: 64 * 1024 * 1024,
        imageLabel: "foo",
        requestedProfileId: "foo",
        requestedProfileSource: "test",
        descriptor: { boot: { inputs: [] } } as never,
      }, {
        onTick: () => {},
        isCurrent: () => true,
        supersededError: () => new Error("superseded"),
      });
    return {
      terminalSession: (await compose(plain)).terminalSession,
      refusal: await compose(command).then(() => "", (error: Error) => error.message),
    };
  }, { composerUrl: new URL(`/@fs/${composerPath}`, baseURL).href, plain: await image(), command: await image({ shellCommand: "baz" }) });
  expect(result.terminalSession).toBeNull();
  expect(result.refusal).toContain("declares a shell command but has no /etc/kandelo/experimental-terminal-session.json");
});

test("compressed source decodes into a bounded OPFS staging file", async ({ playwright, browserName, baseURL }, testInfo) => {
  const image = await imageWithState("compressed");
  const compressed = zstdCompressSync(Buffer.from(image));
  const imageUrl = new URL("/fixed-composer-compressed.kandelo-disk", baseURL).href;
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async (page) => {
    await page.route(imageUrl, (route) => route.fulfill({ body: compressed }));
    return page.evaluate(async ({ sourceStageUrl, imageUrl }) => {
      const { stageRawVfsSourceImage } = await import(sourceStageUrl);
      const downloads: number[] = [];
      const decompressions: { completed: number; total?: number; status: string }[] = [];
      const source = await stageRawVfsSourceImage(await fetch(imageUrl),
        (loaded) => downloads.push(loaded), undefined, undefined,
        (progress) => decompressions.push(progress));
      try {
        const file = await source.file.getFile();
        return {
          length: source.integrity.length,
          magic: Array.from(new Uint8Array(await file.slice(0, 4).arrayBuffer())),
          downloaded: downloads.at(-1),
          decompressed: decompressions.at(-1),
          incremental: decompressions.some((progress) => progress.completed > 0 && progress.status === "loading"),
        };
      } finally {
        await source.remove();
      }
    }, {
      sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href,
      imageUrl,
    });
  });
  expect(result).toEqual({
    length: image.byteLength, magic: Array.from(image.subarray(0, 4)),
    downloaded: compressed.byteLength,
    decompressed: { completed: image.byteLength, total: image.byteLength, status: "complete" },
    incremental: true,
  });
});

for (const compressed of [false, true]) {
test(`source staging snapshots pinned ${compressed ? "compressed" : "raw"} producer windows before callbacks`, async ({ playwright, browserName, baseURL }, testInfo) => {
  const image = await imageWithState("owned-authenticated-source", 128 * 1024);
  const input = compressed ? zstdCompressSync(Buffer.from(image)) : Buffer.from(image);
  const expectedSource = createHash("sha256").update(input).digest("hex");
  const expectedImage = createHash("sha256").update(image).digest("hex");
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async page => {
    return page.evaluate(async ({ sourceStageUrl, bytes, expectedSource }) => {
      const { stageRawVfsSourceImage } = await import(sourceStageUrl);
      const borrowed = new Uint8Array(bytes);
      const response = new Response(new ReadableStream({ start(controller) { controller.enqueue(borrowed); controller.close(); } }));
      const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay", { create: true });
      const before: string[] = [];
      for await (const name of directory.keys()) before.push(name);
      let changed = false;
      let digest: string | null = null;
      let refusal = "";
      try {
        const source = await stageRawVfsSourceImage(response, () => {
          if (!changed) { borrowed.fill(217); changed = true; }
        }, directory, { bytes: borrowed.length, sha256: expectedSource });
        try {
          digest = Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", await (await source.file.getFile()).arrayBuffer())),
            byte => byte.toString(16).padStart(2, "0")).join("");
          if (digest !== source.integrity.imageSha256) throw new Error("Staged digest differs from stored bytes");
        } finally { await source.remove(); }
      } catch (error) { refusal = String(error); }
      const after: string[] = [];
      for await (const name of directory.keys()) after.push(name);
      return { changed, digest, refusal, before: before.sort(), after: after.sort() };
    }, { sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href, bytes: Array.from(input), expectedSource });
  });
  expect(result.changed).toBe(true);
  if (result.digest !== null) { expect(result.digest).toBe(expectedImage); expect(result.refusal).toBe(""); }
  else expect(result.refusal).not.toBe("");
  expect(result.after).toEqual(result.before);
});
}

test("source staging rejects an advertised body beyond its OPFS bound", async ({ playwright, browserName, baseURL }, testInfo) => {
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async (page) => {
    return page.evaluate(async (sourceStageUrl) => {
      const { MAX_STAGED_VFS_IMAGE_BYTES, stageRawVfsSourceImage } = await import(sourceStageUrl);
      const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle(
        "kandelo-persistent-overlay", { create: true },
      );
      const before: string[] = [];
      for await (const name of directory.keys()) before.push(name);
      const response = new Response(new ReadableStream<Uint8Array>({
        pull(controller) { controller.enqueue(new Uint8Array([1, 2, 3, 4])); controller.close(); },
      }), { headers: { "content-length": String(MAX_STAGED_VFS_IMAGE_BYTES + 1) } });
      let error = "";
      try {
        await stageRawVfsSourceImage(response, () => {}, directory);
      } catch (caught) {
        error = String(caught);
      }
      const staged: string[] = [];
      for await (const name of directory.keys()) staged.push(name);
      return { error, before: before.sort(), staged: staged.sort(), bound: MAX_STAGED_VFS_IMAGE_BYTES };
    }, new URL(`/@fs/${sourceStagePath}`, baseURL).href);
  });
  expect(result.bound).toBe(64 * 1024 * 1024 * 1024);
  expect(result.error).toContain("VFS source exceeds its staged byte bound");
  expect(result.staged).toEqual(result.before);
});

test("compressed source rejects oversized windows without publishing a stage", async ({ playwright, browserName, baseURL }, testInfo) => {
  const frame = Buffer.from([0x28, 0xb5, 0x2f, 0xfd, 0x00, 0xff, 0x01, 0x00, 0x00]);
  const imageUrl = new URL("/fixed-composer-bad-window.kandelo-disk", baseURL).href;
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async (page) => {
    await page.route(imageUrl, (route) => route.fulfill({ body: frame }));
    return page.evaluate(async ({ sourceStageUrl, imageUrl }) => {
      const { stageRawVfsSourceImage } = await import(sourceStageUrl);
      const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle(
        "kandelo-persistent-overlay", { create: true },
      );
      const before: string[] = [];
      for await (const name of directory.keys()) before.push(name);
      let error = "";
      try {
        await stageRawVfsSourceImage(await fetch(imageUrl), () => {}, directory);
      } catch (caught) {
        error = String(caught);
      }
      const after: string[] = [];
      for await (const name of directory.keys()) after.push(name);
      return { error, before: before.sort(), after: after.sort() };
    }, {
      sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href,
      imageUrl,
    });
  });
  expect(result.error).toContain("streaming window bound");
  expect(result.after).toEqual(result.before);
});

test("compressed source larger than the composer VFS budget stages without a decoded page buffer", async ({ playwright, browserName, baseURL }, testInfo) => {
  test.setTimeout(120_000);
  const image = await imageWithState("compressed-large", 68 * 1024 * 1024);
  const compressed = zstdCompressSync(Buffer.from(image));
  const imageUrl = new URL("/fixed-composer-large-compressed.kandelo-disk", baseURL).href;
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async (page) => {
    await page.route(imageUrl, (route) => route.fulfill({ body: compressed }));
    return page.evaluate(async ({ sourceStageUrl, imageUrl }) => {
      const { stageRawVfsSourceImage } = await import(sourceStageUrl);
      const source = await stageRawVfsSourceImage(await fetch(imageUrl), () => {});
      try {
        const file = await source.file.getFile();
        return {
          length: source.integrity.length,
          fileLength: file.size,
          magic: Array.from(new Uint8Array(await file.slice(0, 4).arrayBuffer())),
        };
      } finally {
        await source.remove();
      }
    }, {
      sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href,
      imageUrl,
    });
  });
  expect(result.length).toBe(image.byteLength);
  expect(result.length).toBeGreaterThan(64 * 1024 * 1024);
  expect(result.fileLength).toBe(image.byteLength);
  expect(result.magic).toEqual(Array.from(image.subarray(0, 4)));
});

test("compressed source stages more than 1 GiB without an image-sized buffer", async ({ playwright, browserName, baseURL }, testInfo) => {
  test.skip(!process.env.KANDELO_LARGE_SOURCE_STAGE, "requires the opt-in large source staging run");
  test.setTimeout(600_000);
  const frameBytes = 1024 * 1024;
  const frameCount = 1025;
  const frame = zstdCompressSync(Buffer.alloc(frameBytes));
  const compressed = Buffer.concat(Array.from({ length: frameCount }, () => frame));
  const imageUrl = new URL("/fixed-composer-over-gib-compressed.kandelo-disk", baseURL).href;
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async (page) => {
    await page.route(imageUrl, (route) => route.fulfill({ body: compressed }));
    return page.evaluate(async ({ sourceStageUrl, imageUrl }) => {
      const { stageRawVfsSourceImage } = await import(sourceStageUrl);
      const source = await stageRawVfsSourceImage(await fetch(imageUrl), () => {});
      try {
        const file = await source.file.getFile();
        return {
          length: source.integrity.length,
          fileLength: file.size,
          chunks: source.integrity.imageSha256 === undefined ? 0 : 1,
          lastByte: new Uint8Array(await file.slice(-1).arrayBuffer())[0],
        };
      } finally {
        await source.remove();
      }
    }, {
      sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href,
      imageUrl,
    });
  });
  expect(result).toEqual({
    length: frameBytes * frameCount,
    fileLength: frameBytes * frameCount,
    chunks: 1,
    lastByte: 0,
  });
});

test("compressed source accepts concatenated frames and skips bounded padding", async ({ playwright, browserName, baseURL }, testInfo) => {
  const image = await imageWithState("concatenated");
  const middle = Math.floor(image.byteLength / 2);
  const padding = Buffer.from([0x50, 0x2a, 0x4d, 0x18, 0x03, 0x00, 0x00, 0x00, 1, 2, 3]);
  const compressed = Buffer.concat([
    zstdCompressSync(Buffer.from(image.subarray(0, middle))),
    padding,
    zstdCompressSync(Buffer.from(image.subarray(middle))),
  ]);
  const imageUrl = new URL("/fixed-composer-multiframe.kandelo-disk", baseURL).href;
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async (page) => {
    await page.route(imageUrl, (route) => route.fulfill({ body: compressed }));
    return page.evaluate(async ({ sourceStageUrl, imageUrl }) => {
      const { stageRawVfsSourceImage } = await import(sourceStageUrl);
      const source = await stageRawVfsSourceImage(await fetch(imageUrl), () => {});
      try {
        const bytes = new Uint8Array(await (await source.file.getFile()).arrayBuffer());
        return { length: bytes.byteLength, last: Array.from(bytes.subarray(-16)) };
      } finally {
        await source.remove();
      }
    }, {
      sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href,
      imageUrl,
    });
  });
  expect(result).toEqual({ length: image.byteLength, last: Array.from(image.subarray(-16)) });
});

test("truncated compressed source removes its partial OPFS stage", async ({ playwright, browserName, baseURL }, testInfo) => {
  const compressed = zstdCompressSync(Buffer.from(await imageWithState("truncated")));
  const imageUrl = new URL("/fixed-composer-truncated.kandelo-disk", baseURL).href;
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async (page) => {
    await page.route(imageUrl, (route) => route.fulfill({ body: compressed.subarray(0, compressed.byteLength - 4) }));
    return page.evaluate(async ({ sourceStageUrl, imageUrl }) => {
      const { stageRawVfsSourceImage } = await import(sourceStageUrl);
      const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle(
        "kandelo-persistent-overlay", { create: true },
      );
      const before: string[] = [];
      for await (const name of directory.keys()) before.push(name);
      let error = "";
      try {
        await stageRawVfsSourceImage(await fetch(imageUrl), () => {}, directory);
      } catch (caught) {
        error = String(caught);
      }
      const after: string[] = [];
      for await (const name of directory.keys()) after.push(name);
      return { error, before: before.sort(), after: after.sort() };
    }, {
      sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href,
      imageUrl,
    });
  });
  expect(result.error).toContain("truncated");
  expect(result.after).toEqual(result.before);
});

test("source staging reclaims abandoned files without deleting an active source", async ({ playwright, browserName, baseURL }, testInfo) => {
  const image = await imageWithState("source-lock");
  const imageUrl = new URL("/fixed-composer-source-lock.vfs", baseURL).href;
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async (page) => {
    await page.route(imageUrl, (route) => route.fulfill({ body: Buffer.from(image) }));
    return page.evaluate(async ({ sourceStageUrl, imageUrl }) => {
      const { stageRawVfsSourceImage } = await import(sourceStageUrl);
      const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle(
        "kandelo-persistent-overlay", { create: true },
      );
      const orphanName = `source-${crypto.randomUUID()}.vfs`;
      const orphan = await directory.getFileHandle(orphanName, { create: true });
      const writable = await orphan.createWritable();
      await writable.write(new Uint8Array([1, 2, 3]));
      await writable.close();
      const first = await stageRawVfsSourceImage(await fetch(imageUrl), () => {}, directory);
      try {
        const second = await stageRawVfsSourceImage(await fetch(imageUrl), () => {}, directory);
        try {
          const names: string[] = [];
          for await (const name of directory.keys()) names.push(name);
          return {
            orphanPresent: names.includes(orphanName),
            activeSources: names.filter((name) => name.startsWith("source-")).length,
            firstLength: (await first.file.getFile()).size,
            secondLength: (await second.file.getFile()).size,
          };
        } finally {
          await second.remove();
        }
      } finally {
        await first.remove();
      }
    }, {
      sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href,
      imageUrl,
    });
  });
  expect(result).toEqual({
    orphanPresent: false,
    activeSources: 2,
    firstLength: image.byteLength,
    secondLength: image.byteLength,
  });
});

test("source staging keeps busy files and retries abandoned cleanup after their handles close", async ({ playwright, browserName, baseURL }, testInfo) => {
  const image = await imageWithState("busy-source");
  const imageUrl = new URL("/fixed-composer-busy-source.vfs", baseURL).href;
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async page => {
    await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(image) }));
    return page.evaluate(async ({ sourceStageUrl, imageUrl }) => {
      const { stageRawVfsSourceImage } = await import(sourceStageUrl);
      const root = await navigator.storage.getDirectory();
      const directoryName = `busy-source-${crypto.randomUUID()}`;
      const directory = await root.getDirectoryHandle(directoryName, { create: true });
      const workers: Worker[] = [];
      const closers: Array<() => Promise<void>> = [];
      const sources: Array<{ file: FileSystemFileHandle; remove(): Promise<void> }> = [];
      const holdFile = async (name: string) => {
        const url = URL.createObjectURL(new Blob([`
          let handle;
          self.onmessage = async ({ data }) => {
            try {
              if (data.close) {
                handle.close();
                handle = null;
              } else {
                const root = await navigator.storage.getDirectory();
                const directory = await root.getDirectoryHandle(data.directoryName);
                const file = await directory.getFileHandle(data.name, { create: true });
                handle = await file.createSyncAccessHandle();
              }
              self.postMessage({ ready: true });
            } catch (error) { self.postMessage({ error: String(error) }); }
          };
        `], { type: "text/javascript" }));
        const worker = new Worker(url);
        workers.push(worker);
        const request = (message: unknown) => new Promise<void>((resolve, reject) => {
          const timer = setTimeout(() => { cleanup(); reject(new Error("source handle fixture timed out")); }, 10_000);
          const cleanup = () => { clearTimeout(timer); worker.removeEventListener("message", receive); };
          const receive = (event: MessageEvent) => {
            cleanup();
            if (event.data.error) reject(new Error(event.data.error));
            else resolve();
          };
          worker.addEventListener("message", receive);
          worker.postMessage(message);
        });
        await request({ directoryName, name });
        URL.revokeObjectURL(url);
        let closed = false;
        const close = async () => {
          if (closed) return;
          await request({ close: true });
          closed = true;
          worker.terminate();
        };
        closers.push(close);
        return close;
      };
      const names = async () => {
        const found: string[] = [];
        for await (const name of directory.keys()) found.push(name);
        return found;
      };
      const stage = async () => {
        const source = await stageRawVfsSourceImage(await fetch(imageUrl), () => {}, directory);
        sources.push(source);
        return source;
      };
      try {
        // A document can lose its Web Locks while its worker's OPFS handle
        // is still closing. The file lock remains authoritative for deletion.
        const orphanName = `source-${crypto.randomUUID()}.vfs`;
        const closeOrphan = await holdFile(orphanName);
        const first = await stage();
        const busyOrphanRetained = (await names()).includes(orphanName);

        const closeFirst = await holdFile(first.file.name);
        let removalError = "";
        try { await first.remove(); }
        catch (error) { removalError = (error as DOMException).name; }
        await closeFirst();
        await stage();
        const ownedSourceRetained = (await names()).includes(first.file.name);

        await closeOrphan();
        await stage();
        return {
          busyOrphanRetained, removalError, ownedSourceRetained,
          orphanReclaimed: !(await names()).includes(orphanName),
          ownedLength: (await first.file.getFile()).size,
        };
      } finally {
        for (const close of closers) await close();
        for (const worker of workers) worker.terminate();
        for (const source of sources) await source.remove().catch(() => {});
        await root.removeEntry(directoryName, { recursive: true });
      }
    }, { sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href, imageUrl });
  });
  expect(result).toEqual({
    busyOrphanRetained: true, removalError: "NoModificationAllowedError",
    ownedSourceRetained: true, orphanReclaimed: true, ownedLength: image.byteLength,
  });
});

test("Pages product streams authenticated compressed bytes without eager activation", async ({ playwright, browserName, baseURL }, testInfo) => {
  const image = await imageWithState("pages-positioned");
  const compressed = zstdCompressSync(Buffer.from(image));
  const digest = createHash("sha256").update(compressed).digest("hex");
  const productPath = `/products/browser-main-shell/sha256-${digest}/browser-main-shell-1.kandelo-disk`;
  const badDigest = "0".repeat(64);
  const badPath = `/products/browser-main-shell/sha256-${badDigest}/browser-main-shell-1.kandelo-disk`;
  const result = await withOpfsPage(playwright, browserName, baseURL!, testInfo, async (page) => {
    await page.route(new URL(productPath, baseURL).href, (route) => route.fulfill({ body: compressed }));
    await page.route(new URL(badPath, baseURL).href, (route) => route.fulfill({ body: compressed }));
    return page.evaluate(async ({ loaderUrl, productPath, badPath, digest, badDigest, encodedLength }) => {
      const { createPagesVfsProductLoaderForBase } = await import(loaderUrl);
      const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle(
        "kandelo-persistent-overlay", { create: true },
      );
      const makeEntry = (path: string, sha256: string) => ({
        id: "browser-main-shell", load: "eager" as const,
        path, sha256, bytes: encodedLength,
      });
      let requests = 0;
      const loader = createPagesVfsProductLoaderForBase(
        [makeEntry(productPath, digest)],
        (url: string, init: RequestInit) => { requests++; return fetch(url, init); },
        "/",
        { prefetchEager: false },
      );
      const resolved = await loader.resolve("browser-main-shell");
      const beforeActivation = requests;
      const activation = await loader.activatePositioned("browser-main-shell", directory);
      const length = activation.source.integrity.length;
      const fileLength = (await activation.source.file.getFile()).size;
      await activation.source.remove();
      const badLoader = createPagesVfsProductLoaderForBase(
        [makeEntry(badPath, badDigest)],
        (url: string, init: RequestInit) => fetch(url, init),
        "/",
        { prefetchEager: false },
      );
      let error = "";
      try {
        await badLoader.activatePositioned("browser-main-shell", directory);
      } catch (caught) {
        error = String(caught);
      }
      const names: string[] = [];
      for await (const name of directory.keys()) names.push(name);
      return {
        resolvedUrl: resolved.imageUrl,
        beforeActivation,
        requests,
        length,
        fileLength,
        error,
        sourceFiles: names.filter((name) => name.startsWith("source-")),
      };
    }, {
      loaderUrl: new URL(`/@fs/${pagesLoaderPath}`, baseURL).href,
      productPath,
      badPath,
      digest,
      badDigest,
      encodedLength: compressed.byteLength,
    });
  });
  expect(result.resolvedUrl).toBe(new URL(productPath, baseURL).href);
  expect(result.beforeActivation).toBe(0);
  expect(result.requests).toBe(1);
  expect(result.length).toBe(image.byteLength);
  expect(result.fileLength).toBe(image.byteLength);
  expect(result.error).toContain("SHA-256");
  expect(result.sourceFiles).toEqual([]);
});
