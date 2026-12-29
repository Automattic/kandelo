import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test as baseTest } from "../playwright-test";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { tryResolveBinary } from "../../../host/node/src/binary-resolver";
import { startDeferredByteServer, type DeferredByteServer } from "../../../host/test/fixtures/deferred-byte-server";
import { startDeferredArchiveServer } from "../../../host/test/fixtures/deferred-archive-server";
import { wideDirectoryImage } from "../../../host/test/fixtures/wide-directory-image";
import { hostTransportMetadataImage } from "../../../host/test/fixtures/host-transport-metadata-image";
import { developmentInodeCapacityImage, developmentInodeCapacityScript } from "../../../host/test/fixtures/development-inode-capacity";

const repoRoot = resolve(import.meta.dirname, "../../..");
const kernelPath = tryResolveBinary("kernel.wasm");
const bashPath = tryResolveBinary("programs/wasm32/bash/bash.wasm");
const coreutilsPath = tryResolveBinary("programs/wasm32/coreutils/coreutils.wasm");

const test = baseTest.extend<{
  slowServer: DeferredByteServer;
  stalledServer: DeferredByteServer;
}>({
  stalledServer: async ({}, use) => {
    const server = await startDeferredByteServer(bashPath === null ? 8 : readFileSync(bashPath).byteLength, { stall: true });
    try { await use(server); } finally { await server.close(); }
  },
  slowServer: async ({}, use) => {
    const server = await startDeferredByteServer(5 * 64 * 1024, { chunkBytes: 64 * 1024, chunkDelayMs: 8_000 });
    try { await use(server); } finally { await server.close(); }
  },
  page: async ({ playwright, browserName }, use, testInfo) => {
    const profile = mkdtempSync(join(tmpdir(), "kandelo-inode-capacity-browser-"));
    const projectUse = testInfo.project.use as {
      channel?: string;
      launchOptions?: Record<string, unknown>;
      proxy?: Record<string, unknown>;
      extraHTTPHeaders?: Record<string, string>;
    };
    try {
      const context = await playwright[browserName].launchPersistentContext(profile, {
        channel: projectUse.channel,
        proxy: projectUse.proxy as never,
        extraHTTPHeaders: projectUse.extraHTTPHeaders,
        ...(projectUse.launchOptions ?? {}),
      });
      try {
        await use(context.pages()[0] ?? await context.newPage());
      } finally {
        await context.close();
      }
    } finally {
      rmSync(profile, { recursive: true, force: true });
    }
  },
});

test("OPFS creates and recovers more small files than the old shell headroom", async ({ page, baseURL }, testInfo) => {
  test.setTimeout(180_000);
  if (kernelPath === null || bashPath === null || coreutilsPath === null) {
    throw new Error("The built kernel, Bash, and coreutils are required");
  }
  const image = await developmentInodeCapacityImage(readFileSync(bashPath), readFileSync(coreutilsPath));
  const kernelUrl = new URL("/development-inodes-kernel.wasm", baseURL).href;
  const imageUrl = new URL("/development-inodes.vfs", baseURL).href;
  const moduleUrl = new URL("/@fs/" + join(repoRoot, "host/web/src/browser-kernel-host.ts"), baseURL).href;
  await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(kernelPath) }));
  await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(image) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const observations = await page.evaluate(async ({ kernelUrl, imageUrl, moduleUrl, script }) => {
    const { BrowserKernel } = await import(moduleUrl);
    const root = await navigator.storage.getDirectory();
    const name = "development-inodes-" + crypto.randomUUID();
    const base = await root.getFileHandle(name, { create: true });
    const writer = await base.createWritable();
    await writer.write(await (await fetch(imageUrl)).arrayBuffer());
    await writer.close();
    const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
    const observations: { phase: string; code: number; output: string; bootPages: number; finalPages: number }[] = [];
    for (const phase of ["create", "recover"]) {
      let output = "";
      const decoder = new TextDecoder();
      const kernel = new BrowserKernel({
        kernelMaxPages: 2048,
        onStdout: bytes => { output += decoder.decode(bytes); },
        onStderr: bytes => { output += decoder.decode(bytes); },
      });
      try {
        await kernel.initFromOpfsImage({
          kernelWasm, vfsImageFile: base, persistentComputerName: name,
          experimentalResizablePersistenceName: name, requireExistingRootfsPersistence: phase === "recover",
        });
        const bootPages = await kernel.getKernelMemoryPages();
        const { exit } = await kernel.spawnFromVfs("/bin/bash", ["bash", "-c", script, "bash", phase], { uid: 0, gid: 0 });
        observations.push({ phase, code: await exit, output, bootPages, finalPages: await kernel.getKernelMemoryPages() });
      } finally {
        await kernel.destroy();
      }
      const failure = kernel.getPersistenceShutdownFailure();
      if (failure !== null) throw new Error(failure);
    }
    return observations;
  }, { kernelUrl, imageUrl, moduleUrl, script: developmentInodeCapacityScript });
  await testInfo.attach("development-inode-capacity", { body: JSON.stringify(observations), contentType: "application/json" });
  const stats = observations.map(({ phase, code, output, bootPages, finalPages }) => {
    expect(code, output).toBe(0);
    expect(bootPages).toBeGreaterThan(0);
    expect(finalPages).toBeLessThanOrEqual(1024);
    const match = output.match(new RegExp(`INODE_WORKLOAD_OK ${phase} (.*)`));
    expect(match, output).not.toBeNull();
    return match![1];
  });
  expect(stats[1]).toBe(stats[0]);
  console.info(`${testInfo.project.name} development inode workload (64 KiB kernel pages):`, JSON.stringify(observations));
});

for (const scenario of [
  { title: "OPFS preserves a sparse-file mapping after oversized mmap and mremap refuse under a 64 MiB kernel",
    fixture: "persistence-mapping-memory.wasm", capacity: 64 * 1024 * 1024, kernelMaxPages: 1024,
    marker: "MAPPING_MEMORY_REFUSAL_VERIFIED" },
  { title: "OPFS bounds combined namespace, mapping and writeback pressure and recovers accepted state",
    fixture: "persistence-aggregate-pressure.wasm", capacity: 512 * 1024 * 1024, kernelMaxPages: 3072,
    marker: "AGGREGATE_PRESSURE_VERIFIED" },
]) {
  test(scenario.title, async ({ page, baseURL }, testInfo) => {
    test.setTimeout(180_000);
    if (kernelPath === null) throw new Error("kernel artifact is required");
    const filesystem = KandeloImageFs.create();
    filesystem.setImageCapacity(scenario.capacity);
    filesystem.mkdir("/bin", 0o755);
    filesystem.writeFile("/bin/mapping-memory", readFileSync(join(repoRoot,
      "local-binaries/test-fixtures/wasm32", scenario.fixture)), 0o755);
    const image = filesystem.exportImage();
    const kernelUrl = new URL("/mapping-memory-kernel.wasm", baseURL).href;
    const imageUrl = new URL("/mapping-memory.vfs", baseURL).href;
    const moduleUrl = new URL("/@fs/" + join(repoRoot, "host/web/src/browser-kernel-host.ts"), baseURL).href;
    await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(kernelPath) }));
    await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(image) }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const result = await page.evaluate(async ({ kernelUrl, imageUrl, moduleUrl, kernelMaxPages }) => {
      const { BrowserKernel } = await import(moduleUrl);
      const root = await navigator.storage.getDirectory();
      const name = "mapping-memory-" + crypto.randomUUID();
      const directory = await root.getDirectoryHandle(name, { create: true });
      const base = await directory.getFileHandle("base", { create: true });
      const writer = await base.createWritable();
      await writer.write(await (await fetch(imageUrl)).arrayBuffer());
      await writer.close();
      const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
      const phases: { recovered: boolean; code: number; output: string; pages: number }[] = [];
      let closed = true;
      try {
        for (const recovered of [false, true]) {
          let output = "";
          const decoder = new TextDecoder();
          const kernel = new BrowserKernel({ kernelMaxPages,
            onStdout: bytes => { output = (output + decoder.decode(bytes)).slice(-16384); },
            onStderr: bytes => { output = (output + decoder.decode(bytes)).slice(-16384); },
          });
          closed = false;
          try {
            await kernel.initFromOpfsImage({
              kernelWasm, vfsImageFile: base, persistentComputerName: name,
              experimentalResizablePersistenceName: name, requireExistingRootfsPersistence: recovered,
            });
            const { exit } = await kernel.spawnFromVfs("/bin/mapping-memory",
              ["mapping-memory", recovered ? "verify" : "write"], { uid: 0, gid: 0 });
            phases.push({ recovered, code: await exit, output, pages: await kernel.getKernelMemoryPages() });
          } finally {
            await kernel.destroy();
            closed = true;
          }
        }
        return phases;
      } finally {
        if (closed) {
          await root.removeEntry(name, { recursive: true });
          const overlays = await root.getDirectoryHandle("kandelo-persistent-overlay");
          for await (const [entry] of (overlays as any).entries()) {
            if (entry.startsWith(name + ".")) await overlays.removeEntry(entry, { recursive: true });
          }
        }
      }
    }, { kernelUrl, imageUrl, moduleUrl, kernelMaxPages: scenario.kernelMaxPages });
    await testInfo.attach("mapping-memory-phases", { body: JSON.stringify(result), contentType: "application/json" });
    expect(result).toHaveLength(2);
    for (const phase of result) {
      expect(phase.code, phase.output).toBe(0);
      expect(phase.output).toContain(scenario.marker);
      expect(phase.pages).toBeLessThanOrEqual(scenario.kernelMaxPages);
    }
  });
}

test("OPFS starts from an image with many long deferred addresses", async ({ page, baseURL }) => {
  test.setTimeout(120_000);
  if (kernelPath === null) throw new Error("kernel artifact is required");
  const image = await hostTransportMetadataImage(true);
  const imageUrl = new URL("/many-addresses.vfs", baseURL).href;
  const kernelUrl = new URL("/many-addresses-kernel.wasm", baseURL).href;
  const moduleUrl = new URL("/@fs/" + join(repoRoot, "host/web/src/browser-kernel-host.ts"), baseURL).href;
  await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(image) }));
  await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(kernelPath) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async ({ imageUrl, kernelUrl, moduleUrl, last }) => {
    const { BrowserKernel } = await import(moduleUrl);
    const root = await navigator.storage.getDirectory();
    const name = "many-addresses-" + crypto.randomUUID();
    const directory = await root.getDirectoryHandle(name, { create: true });
    const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
    let closed = false;
    try {
      const base = await directory.getFileHandle("base", { create: true });
      const writer = await base.createWritable();
      await writer.write(await (await fetch(imageUrl)).arrayBuffer());
      await writer.close();
      const kernel = new BrowserKernel({ kernelMaxPages: 4096 });
      try {
        await kernel.initFromOpfsImage({ kernelWasm, vfsImageFile: base,
          persistentComputerName: name, experimentalResizablePersistenceName: name });
        return { size: (await kernel.statVfsPath(last))?.size, pages: await kernel.getKernelMemoryPages() };
      } finally { await kernel.destroy(); closed = true; }
    } finally {
      if (closed) {
        await root.removeEntry(name, { recursive: true });
        const overlays = await root.getDirectoryHandle("kandelo-persistent-overlay");
        for await (const filename of (overlays as any).keys()) {
          if (filename.startsWith(name + ".")) await overlays.removeEntry(filename);
        }
      }
    }
  }, { imageUrl, kernelUrl, moduleUrl, last: "/asset-1399" });
  expect(result.size).toBe(1);
  expect(result.pages).toBeLessThanOrEqual(4096);
});

test("OPFS streams a many-file namespace without staging sibling directory names and paths", async ({ page, baseURL }, testInfo) => {
  test.setTimeout(120_000);
  const fixture = wideDirectoryImage();
  const imageUrl = new URL("/wide-directory-image.vfs", baseURL).href;
  const moduleUrl = new URL("/wide-directory-positioned-module.wasm", baseURL).href;
  await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(fixture.image) }));
  await page.route(moduleUrl, route => route.fulfill({ body: readFileSync(join(repoRoot,
    "local-binaries/kandelo_image_module_positioned32.wasm")) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const result = await page.evaluate(async (parameters) => {
    const root = await navigator.storage.getDirectory();
    const name = `wide-directory-${crypto.randomUUID()}`;
    const directory = await root.getDirectoryHandle(name, { create: true });
    const file = await directory.getFileHandle("base", { create: true });
    const writer = await file.createWritable();
    await writer.write(await (await fetch(parameters.imageUrl)).arrayBuffer());
    await writer.close();
    const workerUrl = URL.createObjectURL(new Blob([`
      self.onmessage = async ({ data }) => {
        let handle;
        let result;
        try {
          const { KandeloImageFs } = await import(data.bridgeUrl);
          const root = await navigator.storage.getDirectory();
          const directory = await root.getDirectoryHandle(data.name);
          const file = await directory.getFileHandle("base");
          handle = await file.createSyncAccessHandle();
          const bytes = new Uint8Array(await (await fetch(data.moduleUrl)).arrayBuffer());
          let observedModuleBytes = 0;
          let largestRead = 0;
          const filesystem = KandeloImageFs.createFromPositionedImage(bytes, handle.getSize(), (offset, destination) => {
            observedModuleBytes = Math.max(observedModuleBytes, destination.buffer.byteLength);
            largestRead = Math.max(largestRead, destination.byteLength);
            return handle.read(destination, { at: offset });
          });
          const rootEntries = filesystem.readDirNames("/").length;
          const sample = new TextDecoder().decode(filesystem.readFile(data.samplePath));
          const mode = filesystem.stat(data.samplePath).mode & 0o777;
          result = { observedModuleBytes, largestRead, rootEntries, sample, mode };
        } catch (error) { result = { error: String(error) }; }
        finally {
          try { handle?.close(); } catch (error) { result = { error: String(error) }; }
        }
        self.postMessage(result);
      };
    `], { type: "text/javascript" }));
    const worker = new Worker(workerUrl, { type: "module" });
    try {
      return await new Promise<{
        observedModuleBytes?: number; largestRead?: number;
        rootEntries?: number; sample?: string; mode?: number; error?: string;
      }>((resolve, reject) => {
        worker.onmessage = event => resolve(event.data);
        worker.onerror = event => reject(new Error(event.message));
        worker.postMessage({ ...parameters, name });
      });
    } finally {
      worker.terminate();
      URL.revokeObjectURL(workerUrl);
      await root.removeEntry(name, { recursive: true });
    }
  }, { imageUrl, moduleUrl, samplePath: fixture.samplePath,
    bridgeUrl: new URL(`/@fs/${repoRoot}/images/vfs/lib/kandelo-image-fs.ts`, baseURL).href });
  await testInfo.attach("many-file-directory-memory", { contentType: "application/json",
    body: JSON.stringify({ imageBytes: fixture.image.byteLength, imageSha256: fixture.sha256, ...result }) });
  expect(result.error).toBeUndefined();
  expect(result.rootEntries).toBe(fixture.rootEntries);
  expect(result.sample).toBe("payload");
  expect(result.mode).toBe(0o640);
  expect(result.observedModuleBytes).toBeLessThanOrEqual(64 * 1024 * 1024);
  expect(result.largestRead).toBeLessThanOrEqual(64 * 1024);
});

for (const deflated of [false, true]) {
  test(`OPFS streams large archive members under a 64 MiB kernel ceiling (deflated=${deflated})`, async ({ page, baseURL }, testInfo) => {
    test.skip(kernelPath === null || coreutilsPath === null, "ABI-matched kernel and coreutils are required");
    test.setTimeout(180_000);
    const server = await startDeferredArchiveServer(96 * 1024 * 1024, deflated);
    try {
      const filesystem = KandeloImageFs.create();
      filesystem.setImageCapacity(8 * 1024 * 1024);
      const memberPaths = ["/large", "/reader-1/large", "/reader-2/large"];
      for (const [index, memberPath] of memberPaths.entries()) {
        filesystem.registerLazyArchive({
          url: index === 0 ? server.url : `${server.url}?reader=${index}`,
          entries: server.entries, mountPrefix: memberPath.slice(0, -"large".length),
          integrity: { sha256: server.sha256, bytes: server.size },
        });
      }
      filesystem.mkdir("/bin", 0o755);
      filesystem.writeFile("/bin/coreutils", readFileSync(coreutilsPath!), 0o755);
      const image = filesystem.exportImage();
      const imageUrl = new URL("/large-archive.vfs", baseURL).href;
      const kernelUrl = new URL("/large-archive-kernel.wasm", baseURL).href;
      const moduleUrl = new URL("/@fs/" + join(repoRoot, "host/web/src/browser-kernel-host.ts"), baseURL).href;
      const name = "archive-" + crypto.randomUUID();
      await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(image) }));
      await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(kernelPath!) }));
      await page.goto(new URL("/trap-signal-test.html", baseURL).href);
      const result = await page.evaluate(async ({ imageUrl, kernelUrl, moduleUrl, name, size, memberPaths }) => {
        const { BrowserKernel } = await import(moduleUrl);
        const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle(name, { create: true });
        const original = await directory.getFileHandle("base", { create: true });
        const checkpoint = await directory.getFileHandle("checkpoint", { create: true });
        const writer = await original.createWritable();
        await writer.write(await (await fetch(imageUrl)).arrayBuffer());
        await writer.close();
        const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
        const memory: { phase: string; pages: number }[] = [];
        for (const phase of ["initial", "recover", "checkpoint"]) {
          let stderr = "";
          const kernel = new BrowserKernel({ kernelMaxPages: 1024,
            onStderr: (_pid, bytes) => { stderr += new TextDecoder().decode(bytes); },
          });
          try {
            await kernel.initFromOpfsImage({
              kernelWasm, vfsImageFile: phase === "checkpoint" ? checkpoint : original,
              experimentalResizablePersistenceName: phase === "checkpoint" ? name + "-checkpoint" : name,
              persistentComputerName: phase === "checkpoint" ? name + "-checkpoint" : name,
              requireExistingRootfsPersistence: phase === "recover",
            });
            for (const memberPath of memberPaths) {
              const { exit } = await kernel.spawnFromVfs("/bin/coreutils", ["dd", `if=${memberPath}`, "of=/dev/null", "bs=65536", "status=none"], {
                env: ["PATH=/bin", "HOME=/"], uid: 0, gid: 0,
              });
              if (await exit !== 0) throw new Error("Archive guest read failed: " + stderr);
            }
            const tail = await kernel.readFileRangeFromVfs("/large", size - 65_537, 65_537);
            if (tail?.length !== 65_537 || !tail.every(byte => byte === 86)) throw new Error("Wrong archive tail bytes");
            let total = 0;
            for (let offset = 0; offset < size; offset += 1024 * 1024) {
              const bytes = await kernel.readFileRangeFromVfs("/large", offset, 1024 * 1024);
              if (bytes?.length !== 1024 * 1024 || !bytes.every(byte => byte === 86)) throw new Error("Wrong archive member bytes");
              total += bytes.length;
            }
            if (total !== size) throw new Error("Short archive member");
            memory.push({ phase, pages: await kernel.getKernelMemoryPages() });
            if (phase === "recover") await kernel.exportRootfsImageToFile(checkpoint);
          } finally {
            await kernel.destroy();
          }
        }
        return memory;
      }, { imageUrl, kernelUrl, moduleUrl, name, size: server.memberSize, memberPaths });
      expect(server.requests()).toBe(9);
      expect(result).toHaveLength(3);
      for (const entry of result) expect(entry.pages).toBeLessThanOrEqual(1024);
      await testInfo.attach("archive-kernel-memory-pages", { body: JSON.stringify({ deflated, cachedReaders: 2, activeReaders: 1, memory: result }), contentType: "application/json" });
    } finally {
      await server.close();
    }
  });
}

test("OPFS shutdown cancels admitted deferred exec and preserves dirty files", async ({ page, baseURL, stalledServer }) => {
  test.skip(kernelPath === null || bashPath === null, "ABI-matched kernel and Bash are required");
  test.setTimeout(60_000);
  const program = readFileSync(bashPath!);
  const filesystem = KandeloImageFs.create();
  filesystem.setImageCapacity(8 * 1024 * 1024);
  filesystem.registerLazyFile("/blocked", stalledServer.url, program.byteLength, 0o755,
    createHash("sha256").update(program).digest("hex"));
  const image = filesystem.exportImage();
  const imageUrl = new URL("/cancel-deferred.vfs", baseURL).href;
  const kernelUrl = new URL("/cancel-deferred-kernel.wasm", baseURL).href;
  const moduleUrl = new URL("/@fs/" + join(repoRoot, "host/web/src/browser-kernel-host.ts"), baseURL).href;
  const name = "cancel-read-" + crypto.randomUUID();
  await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(image) }));
  await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(kernelPath!) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  await page.evaluate(async ({ imageUrl, kernelUrl, moduleUrl, name }) => {
    const { BrowserKernel } = await import(moduleUrl);
    const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle(name, { create: true });
    const file = await directory.getFileHandle("base", { create: true });
    const writer = await file.createWritable();
    await writer.write(await (await fetch(imageUrl)).arrayBuffer());
    await writer.close();
    const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
    const diagnostics: string[] = [];
    const kernel = new BrowserKernel({
      kernelMaxPages: 1024,
      onHostDiagnostic: diagnostic => diagnostics.push(diagnostic.source + ": " + diagnostic.message),
    });
    const options = {
      kernelWasm, vfsImageFile: file,
      experimentalResizablePersistenceName: name, persistentComputerName: name,
    };
    await kernel.initFromOpfsImage(options);
    await kernel.writeFileToVfs("/pending", new Uint8Array([1, 2, 3]));
    const pending = kernel.spawnFromVfs("/blocked", ["blocked"]).then(() => false, () => true);
    const finish = async () => {
      await kernel.destroy();
      const failures = diagnostics.filter(message => message.startsWith("kernel worker destroy:"));
      if (failures.length > 0) return { diagnostics: failures };
      const failed = await pending;
      const reopened = new BrowserKernel({ kernelMaxPages: 1024 });
      try {
        await reopened.initFromOpfsImage({ ...options, requireExistingRootfsPersistence: true });
        const bytes = await reopened.readFileFromVfs("/pending");
        return { diagnostics: failures, failed, bytes: bytes === null ? null : [...bytes] };
      } finally {
        await reopened.destroy();
      }
    };
    (globalThis as unknown as { finishPersistentShutdown: typeof finish }).finishPersistentShutdown = finish;
  }, { imageUrl, kernelUrl, moduleUrl, name });
  await stalledServer.requested;
  const result = await page.evaluate(() =>
    (globalThis as unknown as { finishPersistentShutdown(): Promise<unknown> }).finishPersistentShutdown());
  expect(result).toEqual({ diagnostics: [], failed: true, bytes: [1, 2, 3] });
  expect(stalledServer.requests()).toBe(1);
});

test("OPFS deferred reads survive healthy progress beyond thirty seconds", async ({ page, baseURL, slowServer }, testInfo) => {
  test.skip(kernelPath === null, "ABI-matched kernel is required");
  test.setTimeout(90_000);
  const filesystem = KandeloImageFs.create();
  filesystem.setImageCapacity(8 * 1024 * 1024);
  filesystem.registerLazyFile("/slow", slowServer.url, slowServer.size, 0o600, slowServer.sha256);
  const image = filesystem.exportImage();
  const imageUrl = new URL("/slow-deferred.vfs", baseURL).href;
  const kernelUrl = new URL("/slow-deferred-kernel.wasm", baseURL).href;
  const moduleUrl = new URL("/@fs/" + join(repoRoot, "host/web/src/browser-kernel-host.ts"), baseURL).href;
  const name = "slow-read-" + crypto.randomUUID();
  await page.route(imageUrl, route => route.fulfill({ body: Buffer.from(image) }));
  await page.route(kernelUrl, route => route.fulfill({ body: readFileSync(kernelPath!) }));
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const existing = await page.evaluate(async name => {
    const root = await navigator.storage.getDirectory();
    const prefix = name + ".";
    const entries: { name: string; size: number; header: number[] }[] = [];
    try {
      const directory = await root.getDirectoryHandle("kandelo-persistent-overlay");
      for await (const [name, handle] of (directory as any).entries()) {
        if (!name.startsWith(prefix) || handle.kind !== "file") continue;
        const file = await handle.getFile();
        entries.push({ name, size: file.size, header: [...new Uint8Array(await file.slice(0, 96).arrayBuffer())] });
      }
    } catch (error) {
      if (!(error instanceof DOMException && error.name === "NotFoundError")) throw error;
    }
    return entries;
  }, name);
  await testInfo.attach("initial-slow-read-storage", {
    body: Buffer.from(JSON.stringify({ name, imageSha256: createHash("sha256").update(image).digest("hex"), existing })),
    contentType: "application/json",
  });
  expect(existing).toEqual([]);
  const result = await page.evaluate(async ({ imageUrl, kernelUrl, moduleUrl, name }) => {
    const { BrowserKernel } = await import(moduleUrl);
    const directory = await (await navigator.storage.getDirectory()).getDirectoryHandle(name, { create: true });
    const file = await directory.getFileHandle("base", { create: true });
    const writer = await file.createWritable();
    await writer.write(await (await fetch(imageUrl)).arrayBuffer());
    await writer.close();
    const events: { status: string; loadedBytes: number; elapsedMs: number }[] = [];
    let started = 0;
    const kernel = new BrowserKernel({ kernelMaxPages: 1024,
      onLazyDownload: event => events.push({ status: event.status, loadedBytes: event.loadedBytes, elapsedMs: performance.now() - started }),
    });
    try {
      await kernel.initFromOpfsImage({
        kernelWasm: await (await fetch(kernelUrl)).arrayBuffer(),
        vfsImageFile: file,
        experimentalResizablePersistenceName: name,
        persistentComputerName: name,
      });
      started = performance.now();
      try {
        const bytes = await kernel.readFileFromVfs("/slow");
        return { length: bytes?.length, valid: bytes?.every(byte => byte === 86), elapsedMs: performance.now() - started, events };
      } catch (error) {
        return { error: String(error), events, elapsedMs: performance.now() - started };
      }
    } finally {
      await kernel.destroy();
    }
  }, { imageUrl, kernelUrl, moduleUrl, name });
  await testInfo.attach("slow-read-progress", {
    body: JSON.stringify({ ...result, firstChunkDelayMs: slowServer.firstChunkDelayMs() }), contentType: "application/json",
  });
  expect(result.error, JSON.stringify(result)).toBeUndefined();
  expect(result.length).toBe(slowServer.size);
  expect(result.valid).toBe(true);
  expect(result.events.some(event => event.status === "progress" && event.loadedBytes > 0
    && event.loadedBytes < slowServer.size && event.elapsedMs < 30_000)).toBe(true);
  expect(result.elapsedMs).toBeGreaterThanOrEqual(35_000);
  expect(slowServer.requests()).toBe(1);
});

test("OPFS deferred byte storage reclaims terminated owners and preserves live stores", async ({ page, baseURL }) => {
  test.setTimeout(60_000);
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const moduleUrl = new URL("/@fs/" + join(repoRoot, "host/web/src/vfs/opfs-deferred-byte-storage.ts"), baseURL).href;
  const result = await page.evaluate(async (moduleUrl) => {
    const script = new Blob([`
      let storage;
      self.onmessage = async ({ data }) => {
        try {
          const { openOpfsDeferredByteStorage } = await import(data.moduleUrl);
          if (data.operation === "open") {
            storage = await openOpfsDeferredByteStorage();
            storage.writeAt(0, new Uint8Array([7, 8, 9]));
          } else if (data.operation === "collect") {
            await (await openOpfsDeferredByteStorage()).close();
          } else if (data.operation === "read") {
            const bytes = new Uint8Array(3);
            storage.readAt(0, bytes);
            self.postMessage({ bytes: [...bytes] });
            return;
          } else if (data.operation === "close") {
            await storage.close();
          }
          self.postMessage({ ok: true });
        } catch (error) {
          self.postMessage({ error: data.operation + ": " + String(error) });
        }
      };
    `], { type: "text/javascript" });
    const url = URL.createObjectURL(script);
    const workers: Worker[] = [];
    const request = (worker: Worker, operation: string): Promise<{ bytes?: number[] }> => new Promise((resolve, reject) => {
      worker.onmessage = ({ data }) => data.error ? reject(new Error(data.error)) : resolve(data);
      worker.onerror = event => reject(new Error(event.message));
      worker.postMessage({ moduleUrl, operation });
    });
    const open = async () => {
      const worker = new Worker(url, { type: "module" });
      workers.push(worker);
      await request(worker, "open");
      return worker;
    };
    const directory = await (await navigator.storage.getDirectory())
      .getDirectoryHandle("kandelo-deferred-bytes", { create: true });
    const count = async () => {
      let count = 0;
      for await (const name of directory.keys()) if (name.startsWith("spool-")) count++;
      return count;
    };
    await directory.getFileHandle("unrelated", { create: true });
    try {
      const abandoned = await open();
      const live = await open();
      const before = await count();
      abandoned.terminate();
      const collector = await open();
      const deadline = performance.now() + 10_000;
      while (await count() > 2 && performance.now() < deadline) {
        await request(collector, "collect");
      }
      const after = await count();
      const bytes = (await request(live, "read")).bytes;
      await request(live, "close");
      await request(collector, "close");
      const remaining = await count();
      const unrelated = await directory.getFileHandle("unrelated");
      return { before, after, bytes, remaining, unrelated: unrelated.name };
    } finally {
      for (const worker of workers) worker.terminate();
      URL.revokeObjectURL(url);
      await directory.removeEntry("unrelated");
    }
  }, moduleUrl);
  expect(result).toEqual({ before: 2, after: 2, bytes: [7, 8, 9], remaining: 0, unrelated: "unrelated" });
});

test("OPFS deferred resolution isolates deployment aliases", async ({ page, baseURL }) => {
  await page.goto(new URL("/trap-signal-test.html", baseURL).href);
  const modules = Object.fromEntries([
    ["storage", "host/web/src/vfs/opfs-deferred-byte-storage.ts"],
    ["lifecycle", "host/src/process-lifecycle.ts"],
  ].map(([name, path]) => [name, new URL("/@fs/" + join(repoRoot, path!), baseURL).href]));
  const result = await page.evaluate(async modules => {
    const script = new Blob([`
      self.onmessage = async ({ data }) => {
        const stores = [];
        try {
          const { openOpfsDeferredByteStorage } = await import(data.storage);
          const { configureRootfsOverlayFromImage } = await import(data.lifecycle);
          // A kernel stand-in: resolved bytes go into the real OPFS store at
          // per-resource offsets, as the kernel's resolver lays them out.
          const store = await openOpfsDeferredByteStorage();
          stores.push(store);
          const writes = [];
          const requests = new Map();
          const resources = new Map();
          let end = 0;
          // Each call is a kernel entry on a later task, as on the Worker.
          const entry = call => new Promise(resolve => setTimeout(() => resolve(call()), 0));
          const kernel = {
            resolveData: (request, bytes) => entry(() => {
              const resource = requests.get(request);
              writes.push([...bytes]);
              store.writeAt(resource.offset + resource.length, bytes);
              resource.length += bytes.byteLength;
              return 0;
            }),
            resolveEnd: (request, status) => entry(() => {
              const resource = requests.get(request);
              resource.state = status === 0 ? "ready" : "failed";
              resource.errno = status;
              settled();
              return 0;
            }),
          };
          let resolution;
          let settled;
          let next = 1;
          const read = (uri, size, bytes) => {
            let resource = resources.get(uri);
            if (resource === undefined) {
              resource = { offset: end, length: 0, state: "resolving" };
              end += size;
              const request = next++;
              resources.set(uri, resource);
              requests.set(request, resource);
              resolution.resolve(request, uri, size, false);
              return -11;
            }
            if (resource.state === "resolving") return -11;
            if (resource.state === "failed") return resource.errno;
            return store.readAt(resource.offset, bytes.subarray(0, resource.length));
          };
          let calls = 0;
          const addresses = [];
          const native = {
            configureRootfsOverlay(value) {
              resolution = value;
            },
            setRootfsExportLazyResolver() {},
            rootfsResolutionKernel: () => kernel,
          };
          configureRootfsOverlayFromImage(native, {
            imageRead: () => 0, imageLength: 0, nosuid: true,
            resolvedStore: store,
            lazyUrlMap: { first: "https://same.invalid/data", second: "https://same.invalid/data" },
            lazyFetcher: async address => {
              addresses.push(address);
              return new Response(new Uint8Array(8).fill(++calls));
            },
          });
          const reads = [];
          for (const uri of ["first", "second", "first"]) {
            const bytes = new Uint8Array(8);
            let count = read(uri, 8, bytes);
            if (count === -11) {
              await new Promise(resolve => { settled = resolve; });
              count = read(uri, 8, bytes);
            }
            reads.push({ count, bytes: [...bytes] });
          }
          for (const opened of stores) await opened.close();
          self.postMessage({ reads, addresses });
        } catch (error) {
          for (const opened of stores) await opened.close().catch(() => {});
          self.postMessage({ error: String(error) });
        }
      };
    `], { type: "text/javascript" });
    const url = URL.createObjectURL(script);
    const worker = new Worker(url, { type: "module" });
    try {
      return await new Promise((resolve, reject) => {
        worker.onmessage = ({ data }) => data.error ? reject(new Error(data.error)) : resolve(data);
        worker.onerror = event => reject(new Error(event.message));
        worker.postMessage(modules);
      });
    } finally {
      worker.terminate();
      URL.revokeObjectURL(url);
    }
  }, modules);
  expect(result).toEqual({
    reads: [1, 2, 1].map(value => ({ count: 8, bytes: new Array(8).fill(value) })),
    addresses: ["https://same.invalid/data", "https://same.invalid/data"],
  });
});
