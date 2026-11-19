import { createHash } from "node:crypto";
import { createReadStream, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { once } from "node:events";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { zstdCompressSync } from "node:zlib";
import { expect, test, type BrowserType, type Page, type TestInfo } from "../playwright-test";
import { browserProfileLaunchOptions } from "../playwright-storage";
import { routeCurrentImageModules } from "./support/current-image-module";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { tryResolveBinary } from "../../../host/src/binary-resolver";
import type { OpfsImageIntegrity } from "../../../host/src/vfs/opfs-image-reader";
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
const persistenceModulePath = resolve(repoRoot, "apps/browser-demos/pages/kandelo/kernel-host/fixed-persistence-image.ts");
const browserKernelPath = resolve(repoRoot, "host/src/browser-kernel-host.ts");
const fullBrowserProductsReady = [
  "programs/wasm32/bash/bash.wasm",
  "programs/wasm32/shell.kandelo-disk",
].every((path) => {
  try {
    return tryResolveBinary(path) !== null;
  } catch {
    return false;
  }
});
const kernelPath = tryResolveBinary("kernel.wasm") ?? [
  resolve(repoRoot, "target/wasm32-unknown-unknown/release/kandelo_kernel.wasm"),
  resolve(repoRoot, "local-binaries/kernel.wasm"),
].find(existsSync) ?? null;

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
        hasCandidateEvidence: false,
        descriptor: { boot: { inputs: [] } } as never,
        appPath: "/pages/kandelo/",
        proto: "http",
        preforkServiceProcesses: 1,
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

test("composer reuses exact frozen computer image despite a changed source", async ({ page, baseURL }) => {
  test.setTimeout(90_000);
  const firstImage = await imageWithState("abcdefgh");
  const changedImage = await imageWithState("changed!");
  const firstUrl = new URL("/fixed-composer-first.vfs", baseURL).href;
  const changedUrl = new URL("/fixed-composer-changed.vfs", baseURL).href;
  await page.route(firstUrl, (route) => route.fulfill({ body: Buffer.from(firstImage) }));
  await page.route(changedUrl, (route) => route.fulfill({ body: Buffer.from(changedImage) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async ({ composerUrl, firstUrl, changedUrl }) => {
    const { composeImageInWorker } = await import(composerUrl);
    const compose = (imageBytes: Uint8Array, frozenImageBytes?: Uint8Array) =>
      composeImageInWorker({
        imageBytes,
        frozenImageBytes,
        maxVfsByteLength: 64 * 1024 * 1024,
        imageLabel: "persistence probe",
        requestedProfileId: "probe",
        requestedProfileSource: "test",
        hasCandidateEvidence: false,
        descriptor: { boot: { inputs: [] } } as never,
        appPath: "/pages/kandelo/",
        proto: "http",
        preforkServiceProcesses: 1,
      }, {
        onTick: () => {},
        isCurrent: () => true,
        supersededError: () => new Error("superseded"),
      });
    const first = await compose(new Uint8Array(await (await fetch(firstUrl)).arrayBuffer()));
    const frozen = first.imageBytes.slice();
    const restored = await compose(new Uint8Array(await (await fetch(changedUrl)).arrayBuffer()), frozen);
    const changed = await compose(new Uint8Array(await (await fetch(changedUrl)).arrayBuffer()));
    const digest = async (bytes: Uint8Array) => Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))).join(",");
    return {
      exact: await digest(first.imageBytes) === await digest(restored.imageBytes),
      differsFromChangedSource: await digest(restored.imageBytes) !== await digest(changed.imageBytes),
      profile: restored.profileId,
    };
  }, {
    composerUrl: new URL(`/@fs/${composerPath}`, baseURL).href,
    firstUrl,
    changedUrl,
  });
  expect(result).toEqual({ exact: true, differsFromChangedSource: true, profile: "probe" });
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
      let memory: { wasmPages: number; inputWindowPeak: number; callerInputChunkPeak: number; callerInputBackingPeak: number } | undefined;
      const source = await stageRawVfsSourceImage(await fetch(imageUrl), () => {}, undefined, undefined, undefined,
        { onMemoryUsage: (usage) => { memory = usage; } });
      try {
        const file = await source.file.getFile();
        return {
          length: source.integrity.length,
          fileLength: file.size,
          magic: Array.from(new Uint8Array(await file.slice(0, 4).arrayBuffer())),
          memory,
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
  expect(result.memory).toBeDefined();
  expect(result.memory!.wasmPages).toBeLessThanOrEqual(1024);
  expect(result.memory!.inputWindowPeak).toBeLessThanOrEqual(65536);
  expect(result.memory!.callerInputChunkPeak).toBeLessThanOrEqual(65536);
  expect(result.memory!.callerInputBackingPeak).toBeLessThanOrEqual(65536);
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

for (const scenario of [
  { title: "composer VFS budget", fileBytes: 68 * 1024 * 1024, budgetBytes: 64 * 1024 * 1024, memoryProfile: undefined, resizable: false },
  { title: "@slow constrained kernel memory budget", fileBytes: 772 * 1024 * 1024, budgetBytes: 768 * 1024 * 1024, memoryProfile: "constrained", resizable: true },
] as const) {
  test(`positioned install persists writes to an image larger than the ${scenario.title}`, async ({ playwright, browserName, baseURL }, testInfo) => {
    test.setTimeout(scenario.memoryProfile === undefined ? 180_000 : 600_000);
    test.skip(kernelPath === null, "kernel artifact is required");
    const image = await imageWithState("large-image", scenario.fileBytes);
    expect(image.byteLength).toBeGreaterThan(scenario.budgetBytes);
    const fixtureDir = mkdtempSync(join(repoRoot, ".scratch/large-source-"));
    const imagePath = join(fixtureDir, "image.vfs");
    writeFileSync(imagePath, image);
    const server = createServer((_request, response) => {
      response.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-length": String(image.byteLength),
        "access-control-allow-origin": "*",
        "cross-origin-resource-policy": "cross-origin",
      });
      void (async () => {
        for await (const bytes of createReadStream(imagePath, { highWaterMark: 64 * 1024 })) {
          if (!response.write(bytes)) await once(response, "drain");
          await new Promise((resolve) => setTimeout(resolve, 1));
        }
        response.end();
      })().catch(() => response.destroy());
    });
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(0, "127.0.0.1", resolve);
    });
    const address = server.address();
    if (address === null || typeof address === "string") throw new Error("source server has no port");
    const imageUrl = `http://127.0.0.1:${address.port}/image.vfs`;
    const kernelUrl = new URL("/fixed-composer-kernel.wasm", baseURL).href;
    const projectUse = testInfo.project.use;
    const userDataDir = mkdtempSync(join(tmpdir(), "kandelo-composer-large-"));
    const context = await playwright[browserName].launchPersistentContext(userDataDir, {
      channel: projectUse.channel,
      proxy: projectUse.proxy,
      extraHTTPHeaders: projectUse.extraHTTPHeaders,
      ...browserProfileLaunchOptions(browserName, userDataDir, projectUse.launchOptions),
    });
    try {
      await routeCurrentImageModules(context);
      const page = context.pages()[0] ?? await context.newPage();
      await page.route(kernelUrl, (route) => route.fulfill({ body: readFileSync(kernelPath!) }));
      await page.goto(new URL("/trap-signal-test.html", baseURL).href);
      const result = await page.evaluate(async ({ sourceStageUrl, composerUrl, persistenceUrl, browserKernelUrl, imageUrl, kernelUrl, memoryProfile, resizable }) => {
        const { stageRawVfsSourceImage } = await import(sourceStageUrl);
        const { composeImageInWorker } = await import(composerUrl);
        const { loadFixedPersistenceImageHandle } = await import(persistenceUrl);
        const { BrowserKernel } = await import(browserKernelUrl);
        const stagingDirectory = await (await navigator.storage.getDirectory()).getDirectoryHandle(
          "kandelo-persistent-overlay", { create: true },
        );
        const response = await fetch(imageUrl);
        const source = await stageRawVfsSourceImage(response, () => {}, stagingDirectory);
        if (source instanceof Uint8Array) throw new Error("large source was materialized");
        const name = `large-${crypto.randomUUID()}`;
        const identity = "large positioned install";
        let composed;
        try {
          composed = await composeImageInWorker({
            imageBytes: new Uint8Array(),
            positionedSource: { file: source.reference, integrity: source.integrity },
            persistentImage: { name, identity },
            maxVfsByteLength: 64 * 1024 * 1024,
            imageLabel: "large positioned install",
            requestedProfileId: "probe",
            requestedProfileSource: "test",
            hasCandidateEvidence: false,
            descriptor: { boot: { inputs: [] } } as never,
            appPath: "/pages/kandelo/",
            proto: "http",
            preforkServiceProcesses: 1,
          }, {
            onTick: () => {},
            isCurrent: () => true,
            supersededError: () => new Error("superseded"),
          });
        } finally {
          await source.remove();
        }
        const restored = await loadFixedPersistenceImageHandle(name, identity);
        if (restored === null) throw new Error("large image was not published");
        const kernel = new BrowserKernel({ kernelOwnedFs: true, memoryProfile });
        let state: string;
        let largeFileSize: number | undefined;
        let written: string;
        try {
          await kernel.initFromOpfsImage({
            kernelWasm: await (await fetch(kernelUrl)).arrayBuffer(),
            vfsImageFile: restored.file, persistentImageBinding: restored.persistentImageBinding,
            ...(resizable ? { experimentalResizablePersistenceName: name } : { experimentalFixedPersistenceName: name }),
            persistentComputerName: name,
          });
          state = new TextDecoder().decode(await kernel.readFileFromVfs("/state"));
          largeFileSize = (await kernel.statVfsPath("/large"))?.size;
          const { exit } = await kernel.spawnFromVfs("/bin/persistence-overwrite", ["persistence-overwrite"]);
          if (await exit !== 0) throw new Error("large-image guest overwrite failed");
          const tailWrite = await kernel.spawnFromVfs("/bin/persistence-overwrite", ["persistence-overwrite", "large-tail"]);
          if (await tailWrite.exit !== 0) throw new Error("large-image guest tail write failed");
          if (resizable) {
            const created = await kernel.spawnFromVfs("/bin/persistence-overwrite", ["persistence-overwrite", "create-tree"]);
            if (await created.exit !== 0) throw new Error("large-image namespace creation failed");
          }
          written = new TextDecoder().decode(await kernel.readFileFromVfs("/state"));
        } finally {
          await kernel.destroy();
        }
        let snapshotIntegrity: OpfsImageIntegrity | undefined;
        if (memoryProfile === "constrained") {
          const snapshotKernel = new BrowserKernel({ kernelOwnedFs: true, memoryProfile });
          try {
            await snapshotKernel.initFromOpfsImage({
              kernelWasm: await (await fetch(kernelUrl)).arrayBuffer(),
              vfsImageFile: restored.file, persistentImageBinding: restored.persistentImageBinding,
              ...(resizable ? { experimentalResizablePersistenceName: name } : { experimentalFixedPersistenceName: name }),
              persistentComputerName: name,
            });
            const snapshotFile = await stagingDirectory.getFileHandle(`${name}.snapshot`, { create: true });
            snapshotIntegrity = await snapshotKernel.exportRootfsImageToFile(snapshotFile);
          } finally {
            await snapshotKernel.destroy();
          }
        }
        return {
          name,
          identity,
          sourceLength: source.integrity.length,
          composedLength: composed.imageFile?.length,
          returnedBytes: composed.imageBytes.byteLength,
          memoryUsage: composed.memoryUsage,
          state,
          written,
          largeFileSize,
          snapshotIntegrity,
        };
      }, {
        sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href,
        composerUrl: new URL(`/@fs/${composerPath}`, baseURL).href,
        persistenceUrl: new URL(`/@fs/${persistenceModulePath}`, baseURL).href,
        browserKernelUrl: new URL(`/@fs/${browserKernelPath}`, baseURL).href,
        imageUrl,
        kernelUrl,
        memoryProfile: scenario.memoryProfile,
        resizable: scenario.resizable,
      });
      expect(result.sourceLength).toBeGreaterThan(scenario.budgetBytes);
      expect(result.memoryUsage).toBeDefined();
      expect(result.memoryUsage!.sourceBytes).toBe(0);
      expect(result.memoryUsage!.frozenSourceBytes).toBe(0);
      expect(result.memoryUsage!.returnedBytes).toBe(0);
      expect(result.memoryUsage!.wasmPages * 65536).toBeLessThan(result.sourceLength);
      expect(result.memoryUsage!.manifest?.used).toBe(0);
      expect(result.memoryUsage!.manifest!.peak).toBeGreaterThan(0);
      expect(result.memoryUsage!.manifest!.peak).toBeLessThanOrEqual(result.memoryUsage!.manifest!.limit);
      await testInfo.attach("positioned-composer-memory", { contentType: "application/json", body: JSON.stringify(result.memoryUsage) });
      expect(result.composedLength).toBeGreaterThan(scenario.budgetBytes);
      expect(result.returnedBytes).toBe(0);
      expect(result.state).toBe("large-image");
      expect(result.written).toBe("XYrge-image");
      expect(result.largeFileSize).toBe(scenario.fileBytes);
      if (scenario.memoryProfile === "constrained") {
        expect(result.snapshotIntegrity?.length).toBeGreaterThan(scenario.budgetBytes);
      }
      await page.reload();
      const recovered = await page.evaluate(async ({ persistenceUrl, browserKernelUrl, kernelUrl, name, identity, memoryProfile, snapshotIntegrity, resizable }) => {
        const { loadFixedPersistenceImageHandle } = await import(persistenceUrl);
        const { BrowserKernel } = await import(browserKernelUrl);
        const restored = await loadFixedPersistenceImageHandle(name, identity);
        if (restored === null) throw new Error("large image was not retained across page reload");
        const kernel = new BrowserKernel({ kernelOwnedFs: true, memoryProfile });
        let state: string;
        let largeFileSize: number | undefined;
        let tailVerified: boolean;
        let tree: string | undefined;
        try {
          await kernel.initFromOpfsImage({
            kernelWasm: await (await fetch(kernelUrl)).arrayBuffer(),
            vfsImageFile: restored.file, persistentImageBinding: restored.persistentImageBinding,
            ...(resizable ? { experimentalResizablePersistenceName: name } : { experimentalFixedPersistenceName: name }),
            persistentComputerName: name,
          });
          const tailVerify = await kernel.spawnFromVfs("/bin/persistence-overwrite", ["persistence-overwrite", "verify-large-tail"]);
          state = new TextDecoder().decode(await kernel.readFileFromVfs("/state"));
          largeFileSize = (await kernel.statVfsPath("/large"))?.size;
          tailVerified = await tailVerify.exit === 0;
          if (resizable) tree = new TextDecoder().decode((await kernel.readFileFromVfs("/persist-tree/nested/file"))!);
        } finally {
          await kernel.destroy();
        }
        let snapshotState: string | undefined;
        let snapshotTailVerified: boolean | undefined;
        let snapshotTree: string | undefined;
        if (snapshotIntegrity !== undefined) {
          const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay");
          const snapshotFile = await directory.getFileHandle(`${name}.snapshot`);
          const snapshotKernel = new BrowserKernel({ kernelOwnedFs: true, memoryProfile });
          try {
            await snapshotKernel.initFromOpfsImage({
              kernelWasm: await (await fetch(kernelUrl)).arrayBuffer(),
              vfsImageFile: snapshotFile,
              integrity: snapshotIntegrity,
            });
            snapshotState = new TextDecoder().decode(await snapshotKernel.readFileFromVfs("/state"));
            const verify = await snapshotKernel.spawnFromVfs("/bin/persistence-overwrite", ["persistence-overwrite", "verify-large-tail"]);
            snapshotTailVerified = await verify.exit === 0;
            if (resizable) snapshotTree = new TextDecoder().decode((await snapshotKernel.readFileFromVfs("/persist-tree/nested/file"))!);
          } finally {
            await snapshotKernel.destroy();
          }
        }
        return { state, largeFileSize, tailVerified, snapshotState, snapshotTailVerified, tree, snapshotTree };
      }, {
        persistenceUrl: new URL(`/@fs/${persistenceModulePath}`, baseURL).href,
        browserKernelUrl: new URL(`/@fs/${browserKernelPath}`, baseURL).href,
        kernelUrl,
        name: result.name,
        identity: result.identity,
        memoryProfile: scenario.memoryProfile,
        resizable: scenario.resizable,
        snapshotIntegrity: result.snapshotIntegrity,
      });
      expect(recovered).toEqual({
        state: "XYrge-image",
        largeFileSize: scenario.fileBytes,
        tailVerified: true,
        tree: scenario.resizable ? "TREE" : undefined,
        snapshotTree: scenario.resizable ? "TREE" : undefined,
        snapshotState: scenario.memoryProfile === "constrained" ? "XYrge-image" : undefined,
        snapshotTailVerified: scenario.memoryProfile === "constrained" ? true : undefined,
      });
    } finally {
      await context.close();
      rmSync(userDataDir, { recursive: true, force: true });
      await new Promise<void>((resolve) => server.close(() => resolve()));
      rmSync(fixtureDir, { recursive: true, force: true });
    }
  });
}

test("composer stages a persistent image in OPFS without returning its bytes", async ({ playwright, browserName, baseURL }, testInfo) => {
  test.setTimeout(90_000);
  test.skip(kernelPath === null, "kernel artifact is required");
  const projectUse = testInfo.project.use;
  const userDataDir = mkdtempSync(join(tmpdir(), "kandelo-composer-stream-"));
  try {
    const context = await playwright[browserName].launchPersistentContext(userDataDir, {
      channel: projectUse.channel,
      proxy: projectUse.proxy,
      extraHTTPHeaders: projectUse.extraHTTPHeaders,
      ...browserProfileLaunchOptions(browserName, userDataDir, projectUse.launchOptions),
    });
    try {
      await routeCurrentImageModules(context);
      const page = context.pages()[0] ?? await context.newPage();
      const image = await imageWithState("abcdefgh");
      const imageUrl = new URL("/fixed-composer-stream.vfs", baseURL).href;
      const kernelUrl = new URL("/fixed-composer-kernel.wasm", baseURL).href;
      await page.route(imageUrl, (route) => route.fulfill({ body: Buffer.from(image) }));
      await page.route(kernelUrl, (route) => route.fulfill({ body: readFileSync(kernelPath!) }));
      await page.goto(new URL("/trap-signal-test.html", baseURL).href);
      const result = await page.evaluate(async ({ composerUrl, sourceStageUrl, persistenceUrl, browserKernelUrl, imageUrl, kernelUrl }) => {
        const { composeImageInWorker } = await import(composerUrl);
        const { stageRawVfsSourceImage } = await import(sourceStageUrl);
        const { loadFixedPersistenceImageHandle, markFixedPersistenceJournalInitialized } = await import(persistenceUrl);
        const { BrowserKernel } = await import(browserKernelUrl);
        const name = `composer-${crypto.randomUUID()}`;
        const identity = "composer stream probe";
        const journalName = `j-${crypto.randomUUID()}`;
        const ticks: string[] = [];
        const source = await stageRawVfsSourceImage(await fetch(imageUrl), () => {});
        if (source instanceof Uint8Array) throw new Error("raw fixture was treated as compressed");
        const composed = await composeImageInWorker({
          imageBytes: new Uint8Array(),
          positionedSource: {
            file: source.reference,
            integrity: source.integrity,
          },
          persistentImage: { name, identity, journalName },
          maxVfsByteLength: 64 * 1024 * 1024,
          imageLabel: "persistence probe",
          requestedProfileId: "probe",
          requestedProfileSource: "test",
          hasCandidateEvidence: false,
          descriptor: { boot: { inputs: [] } } as never,
          appPath: "/pages/kandelo/",
          proto: "http",
          preforkServiceProcesses: 1,
        }, {
          onTick: (message) => ticks.push(message),
          isCurrent: () => true,
          supersededError: () => new Error("superseded"),
        }).catch((error: unknown) => {
          throw new Error(`${String(error)}; composer ticks: ${ticks.join(" | ")}`);
        });
        await source.remove();
        const restored = await loadFixedPersistenceImageHandle(name, identity);
        if (restored?.journalName !== journalName) throw new Error("journal namespace was not retained");
        const initialJournalPending = restored.journalInitialized === false;
        const kernelBytes = await (await fetch(kernelUrl)).arrayBuffer();
        const open = async (requireExistingRootfsPersistence = false) => {
          const kernel = new BrowserKernel({ kernelOwnedFs: true });
          try {
            await kernel.initFromOpfsImage({
              kernelWasm: kernelBytes,
              vfsImageFile: restored!.file, persistentImageBinding: restored!.persistentImageBinding,
              experimentalFixedPersistenceName: restored.journalName,
              persistentComputerName: name,
              requireExistingRootfsPersistence,
            });
            return kernel;
          } catch (error) {
            await kernel.destroy();
            throw error;
          }
        };
        const firstKernel = await open();
        let initial: string;
        try {
          await markFixedPersistenceJournalInitialized(name, identity, restored);
          initial = new TextDecoder().decode(await firstKernel.readFileFromVfs("/state"));
          const { exit } = await firstKernel.spawnFromVfs("/bin/persistence-overwrite", ["persistence-overwrite"]);
          if (await exit !== 0) throw new Error("guest persistence write failed");
        } finally {
          await firstKernel.destroy();
        }
        const journalReady = (await loadFixedPersistenceImageHandle(name, identity))?.journalInitialized === true;
        const secondKernel = await open(true);
        let recovered: string;
        try {
          recovered = new TextDecoder().decode(await secondKernel.readFileFromVfs("/state"));
        } finally {
          await secondKernel.destroy();
        }
        const overlayDirectory = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay");
        await overlayDirectory.removeEntry(`${journalName}.journal`);
        let missingJournalRejected = false;
        try {
          const unexpectedlyOpened = await open(true);
          await unexpectedlyOpened.destroy();
        } catch (error) {
          missingJournalRejected = String(error).includes("refusing to reset");
        }
        let missingJournalRecreated = true;
        try {
          await overlayDirectory.getFileHandle(`${journalName}.journal`);
        } catch (error) {
          missingJournalRecreated = !(error instanceof DOMException && error.name === "NotFoundError");
        }
        const emptyJournal = await overlayDirectory.getFileHandle(`${journalName}.journal`, { create: true });
        let emptyJournalRejected = false;
        try {
          const unexpectedlyOpened = await open(true);
          await unexpectedlyOpened.destroy();
        } catch (error) {
          emptyJournalRejected = String(error).includes("refusing to reset");
        }
        const supersededName = `composer-${crypto.randomUUID()}`;
        let current = true;
        let superseded = false;
        try {
          await composeImageInWorker({
            imageBytes: new Uint8Array(await (await fetch(imageUrl)).arrayBuffer()),
            persistentImage: { name: supersededName, identity },
            maxVfsByteLength: 64 * 1024 * 1024,
            imageLabel: "persistence probe",
            requestedProfileId: "probe",
            requestedProfileSource: "test",
            hasCandidateEvidence: false,
            descriptor: { boot: { inputs: [] } } as never,
            appPath: "/pages/kandelo/",
            proto: "http",
            preforkServiceProcesses: 1,
          }, {
            onTick: (message) => {
              if (message === "persistent image readback verified") current = false;
            },
            isCurrent: () => current,
            supersededError: () => new Error("superseded"),
          });
        } catch (error) {
          superseded = String(error).includes("superseded");
        }
        const damagedSource = await stageRawVfsSourceImage(await fetch(imageUrl), () => {});
        if (damagedSource instanceof Uint8Array) throw new Error("raw fixture was treated as compressed");
        const damagedBytes = new Uint8Array(await (await fetch(imageUrl)).arrayBuffer());
        damagedBytes[damagedBytes.byteLength - 1] ^= 1;
        const damagedWriter = await damagedSource.file.createWritable();
        await damagedWriter.write(damagedBytes);
        await damagedWriter.close();
        const damagedName = `composer-damaged-${crypto.randomUUID()}`;
        let damagedRefused = false;
        try {
          await composeImageInWorker({
            imageBytes: new Uint8Array(),
            positionedSource: { file: damagedSource.reference, integrity: damagedSource.integrity },
            persistentImage: { name: damagedName, identity },
            maxVfsByteLength: 64 * 1024 * 1024,
            imageLabel: "persistence probe",
            requestedProfileId: "probe",
            requestedProfileSource: "test",
            hasCandidateEvidence: false,
            descriptor: { boot: { inputs: [] } } as never,
            appPath: "/pages/kandelo/",
            proto: "http",
            preforkServiceProcesses: 1,
          }, {
            onTick: () => {},
            isCurrent: () => true,
            supersededError: () => new Error("superseded"),
          });
        } catch (error) {
          damagedRefused = (error as { errno?: number }).errno === 5 && String(error).includes("verifyPositionedSource");
        } finally {
          await damagedSource.remove();
        }
        const pendingName = `composer-pending-${crypto.randomUUID()}`;
        await composeImageInWorker({
          imageBytes: new Uint8Array(await (await fetch(imageUrl)).arrayBuffer()),
          persistentImage: { name: pendingName, identity },
          maxVfsByteLength: 64 * 1024 * 1024,
          imageLabel: "persistence probe",
          requestedProfileId: "probe",
          requestedProfileSource: "test",
          hasCandidateEvidence: false,
          descriptor: { boot: { inputs: [] } } as never,
          appPath: "/pages/kandelo/",
          proto: "http",
          preforkServiceProcesses: 1,
        }, {
          onTick: () => {},
          isCurrent: () => true,
          supersededError: () => new Error("superseded"),
        });
        return {
          pendingName,
          returnedBytes: composed.imageBytes.byteLength,
          stagedLength: composed.imageFile?.length,
          restoredLength: restored?.length,
          profile: restored?.composition.profileId,
          initial,
          recovered,
          initialJournalPending,
          journalReady,
          missingJournalRejected,
          missingJournalRecreated,
          emptyJournalRejected,
          emptyJournalSize: (await emptyJournal.getFile()).size,
          fileMatches: composed.imageFile !== undefined && restored !== null
            ? await composed.imageFile.file.isSameEntry(restored.file)
            : false,
          superseded,
          supersededUnpublished: await loadFixedPersistenceImageHandle(supersededName, identity) === null,
          damagedRefused,
          damagedUnpublished: await loadFixedPersistenceImageHandle(damagedName, identity) === null,
        };
      }, {
        composerUrl: new URL(`/@fs/${composerPath}`, baseURL).href,
        sourceStageUrl: new URL(`/@fs/${sourceStagePath}`, baseURL).href,
        persistenceUrl: new URL(`/@fs/${persistenceModulePath}`, baseURL).href,
        browserKernelUrl: new URL(`/@fs/${browserKernelPath}`, baseURL).href,
        imageUrl,
        kernelUrl,
      });
      expect(result.returnedBytes).toBe(0);
      expect(result.stagedLength).toBeGreaterThan(0);
      expect(result.restoredLength).toBe(result.stagedLength);
      expect(result.profile).toBe("probe");
      expect(result.initial).toBe("abcdefgh");
      expect(result.recovered).toBe("XYcdefgh");
      expect(result.initialJournalPending).toBe(true);
      expect(result.journalReady).toBe(true);
      expect(result.missingJournalRejected).toBe(true);
      expect(result.missingJournalRecreated).toBe(false);
      expect(result.emptyJournalRejected).toBe(true);
      expect(result.emptyJournalSize).toBe(0);
      expect(result.fileMatches).toBe(true);
      expect(result.superseded).toBe(true);
      expect(result.supersededUnpublished).toBe(true);
      expect(result.damagedRefused).toBe(true);
      expect(result.damagedUnpublished).toBe(true);
      await page.reload();
      const pendingBoot = await page.evaluate(async ({ persistenceUrl, browserKernelUrl, kernelUrl, name }) => {
        const { loadFixedPersistenceImageHandle, markFixedPersistenceJournalInitialized } = await import(persistenceUrl);
        const { BrowserKernel } = await import(browserKernelUrl);
        const identity = "composer stream probe";
        const pending = await loadFixedPersistenceImageHandle(name, identity);
        if (pending === null) throw new Error("pending image disappeared after reload");
        const overlayDirectory = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay");
        let journalMissingBeforeBoot = false;
        try {
          await overlayDirectory.getFileHandle(`${pending.journalName}.journal`);
        } catch (error) {
          journalMissingBeforeBoot = error instanceof DOMException && error.name === "NotFoundError";
        }
        const kernel = new BrowserKernel({ kernelOwnedFs: true });
        try {
          await kernel.initFromOpfsImage({
            kernelWasm: await (await fetch(kernelUrl)).arrayBuffer(),
            vfsImageFile: pending.file, persistentImageBinding: pending.persistentImageBinding,
            experimentalFixedPersistenceName: pending.journalName,
            persistentComputerName: name,
            requireExistingRootfsPersistence: pending.journalInitialized,
          });
          await markFixedPersistenceJournalInitialized(name, identity, pending);
          const { exit } = await kernel.spawnFromVfs("/bin/persistence-overwrite", ["persistence-overwrite"]);
          if (await exit !== 0) throw new Error("pending-image guest write failed");
        } finally {
          await kernel.destroy();
        }
        return {
          wasPending: pending.journalInitialized === false,
          journalMissingBeforeBoot,
          nowReady: (await loadFixedPersistenceImageHandle(name, identity))?.journalInitialized === true,
        };
      }, {
        persistenceUrl: new URL(`/@fs/${persistenceModulePath}`, baseURL).href,
        browserKernelUrl: new URL(`/@fs/${browserKernelPath}`, baseURL).href,
        kernelUrl,
        name: result.pendingName,
      });
      expect(pendingBoot).toEqual({ wasPending: true, journalMissingBeforeBoot: true, nowReady: true });
      await page.reload();
      const readyBoot = await page.evaluate(async ({ persistenceUrl, browserKernelUrl, kernelUrl, name }) => {
        const { loadFixedPersistenceImageHandle } = await import(persistenceUrl);
        const { BrowserKernel } = await import(browserKernelUrl);
        const ready = await loadFixedPersistenceImageHandle(name, "composer stream probe");
        if (ready === null) throw new Error("ready image disappeared after reload");
        const kernel = new BrowserKernel({ kernelOwnedFs: true });
        try {
          await kernel.initFromOpfsImage({
            kernelWasm: await (await fetch(kernelUrl)).arrayBuffer(),
            vfsImageFile: ready.file, persistentImageBinding: ready.persistentImageBinding,
            experimentalFixedPersistenceName: ready.journalName,
            persistentComputerName: name,
            requireExistingRootfsPersistence: ready.journalInitialized,
          });
          return {
            ready: ready.journalInitialized,
            state: new TextDecoder().decode(await kernel.readFileFromVfs("/state")),
          };
        } finally {
          await kernel.destroy();
        }
      }, {
        persistenceUrl: new URL(`/@fs/${persistenceModulePath}`, baseURL).href,
        browserKernelUrl: new URL(`/@fs/${browserKernelPath}`, baseURL).href,
        kernelUrl,
        name: result.pendingName,
      });
      expect(readyBoot).toEqual({ ready: true, state: "XYcdefgh" });
    } finally {
      await context.close();
    }
  } finally {
    rmSync(userDataDir, { recursive: true, force: true });
  }
});



test("strict native admission rejects a committed invalid namespace without modifying the journal", async ({ playwright, browserName, baseURL }, testInfo) => {
  test.setTimeout(90_000);
  test.skip(kernelPath === null, "kernel artifact is required");
  const image = await imageWithState("native-admission");
  await withOpfsPage(playwright, browserName, baseURL!, testInfo, async page => {
    const imageUrl = new URL("/native-admission.vfs", baseURL).href;
    const kernelUrl = new URL("/native-admission-kernel.wasm", baseURL).href;
    await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(image) }));
    await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(kernelPath!) }));
    const result = await page.evaluate(async ({ persistenceUrl, browserKernelUrl, imageUrl, kernelUrl }) => {
        const imageSource = (chunks: Iterable<Uint8Array>, payloadLength = Array.isArray(chunks) ? chunks.reduce((total, chunk) => total + chunk.byteLength, 0) : 0) => ({ chunks, payloadLength });
      const { loadFixedPersistenceImageHandle, markFixedPersistenceJournalInitialized,
        saveFixedPersistenceImageStream } = await import(persistenceUrl);
      const { BrowserKernel } = await import(browserKernelUrl);
      const name = `native-admission-${crypto.randomUUID()}`;
      const identity = "strict native admission";
      const composition = {
        imageConfig: { version: 1, defaultProfile: "probe", profiles: { probe: {} } }, profileId: "probe",
        terminalSession: { kind: "kandelo-experimental-terminal-session", version: 1,
          initial: { path: "/bin/persistence-overwrite", argv: ["persistence-overwrite"], uid: 0, gid: 0 } },
        requiredServices: [],
      };
      const image = await saveFixedPersistenceImageStream(name, identity,
        imageSource([new Uint8Array(await (await fetch(imageUrl)).arrayBuffer())]), undefined, composition);
      const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
      const first = new BrowserKernel({ kernelOwnedFs: true });
      try {
        await first.initFromOpfsImage({ kernelWasm, vfsImageFile: image.file, persistentImageBinding: image.persistentImageBinding,
          experimentalFixedPersistenceName: image.journalName, persistentComputerName: name });
        await markFixedPersistenceJournalInitialized(name, identity, image);
      } finally { await first.destroy(); }
      const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle("kandelo-persistent-overlay");
      const journal = await directory.getFileHandle(`${image.journalName}.journal`);
      const original = new Uint8Array(await (await journal.getFile()).arrayBuffer());
      if (original.length !== 72) throw new Error(`Unexpected empty journal length: ${original.length}`);
      const frame = new Uint8Array(83);
      const fields = new DataView(frame.buffer);
      frame.set([75, 84, 88, 78]);
      fields.setUint32(4, frame.length, true);
      fields.setBigUint64(8, 1n, true);
      fields.setUint32(16, 1, true);
      fields.setUint32(20, (~frame.length) >>> 0, true);
      frame.set([1, 255], 24);
      frame.set(new Uint8Array(await crypto.subtle.digest("SHA-256", frame.slice(0, -36))), frame.length - 36);
      frame.set([68, 79, 78, 69], frame.length - 4);
      const damaged = new Uint8Array(original.length + frame.length);
      damaged.set(original);
      damaged.set(frame, original.length);
      const writer = await journal.createWritable();
      await writer.write(damaged);
      await writer.close();
      const selected = await loadFixedPersistenceImageHandle(name, identity);
      if (selected === null) throw new Error("Native-only damage silently reset the computer");
      const kernel = new BrowserKernel({ kernelOwnedFs: true });
      let recovery: string | undefined;
      try {
        await kernel.initFromOpfsImage({ kernelWasm, vfsImageFile: selected.file, persistentImageBinding: selected.persistentImageBinding,
          experimentalFixedPersistenceName: selected.journalName, persistentComputerName: name,
          requireExistingRootfsPersistence: true });
      } catch (error) { recovery = (error as { recovery?: string }).recovery; }
      finally { await kernel.destroy(); }
      const after = new Uint8Array(await (await journal.getFile()).arrayBuffer());
      return { selectedOriginal: selected.journalName === image.journalName, recovery,
        unchanged: after.length === damaged.length && after.every((byte, index) => byte === damaged[index]) };
    }, { persistenceUrl: new URL(`/@fs/${persistenceModulePath}`, baseURL).href,
      browserKernelUrl: new URL(`/@fs/${browserKernelPath}`, baseURL).href, imageUrl, kernelUrl });
    expect(result).toEqual({ selectedOriginal: true, recovery: "no-valid-overlay-generation", unchanged: true });
  });
});
