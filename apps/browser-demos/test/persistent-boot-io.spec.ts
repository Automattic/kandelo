import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect } from "../playwright-test";
import { resolveBinary } from "../../../host/node/src/binary-resolver";
import { persistentBaseFixture, persistentColdPayloadRange } from "../../../host/test/fixtures/persistent-base-image";
import { opfsTest as test } from "./support/opfs-page";

const repository = resolve(import.meta.dirname, "../../..");

test(`OPFS file reads read little more than what is asked for`, async ({ page, baseURL }, testInfo) => {
  test.setTimeout(180_000);
  const temporary = mkdtempSync(join(tmpdir(), "kandelo-browser-file-read-io-"));
  try {
    const fixture = await persistentBaseFixture(temporary, 8 * 1024 * 1024 + 17);
    const imageUrl = new URL("/file-read-io.img", baseURL).href;
    const kernelUrl = new URL("/file-read-io-kernel.wasm", baseURL).href;
    await page.route(imageUrl, route => route.fulfill({ body: readFileSync(fixture.path) }));
    const kernel = readFileSync(resolveBinary("kernel.wasm"));
    await page.route(kernelUrl, route => route.fulfill({ body: kernel }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const measurement = await page.evaluate(async parameters => {
      const NativeWorker = globalThis.Worker;
      let worker: Worker | undefined;
      globalThis.Worker = class extends NativeWorker {
        constructor(url: string | URL, options?: WorkerOptions) {
          const kernel = String(url).includes("browser-kernel-worker-entry");
          super(kernel ? parameters.measuredWorkerUrl : url, options);
          if (kernel) worker = this;
        }
      };
      const name = `file-read-io-${crypto.randomUUID()}`;
      const statistics = async () => {
        if (worker === undefined) throw new Error("kernel worker was not instrumented");
        const channel = new MessageChannel();
        const values = await new Promise<Array<[string, { bytes: number; calls: number; maxRequest: number }]>>((resolve, reject) => {
          const timer = setTimeout(() => { channel.port1.close(); reject(new Error("storage probe did not respond")); }, 10_000);
          channel.port1.onmessage = event => { clearTimeout(timer); channel.port1.close(); resolve(event.data); };
          worker!.postMessage({ type: "kandelo-test-storage-stats" }, [channel.port2]);
        });
        const base = new Map(values).get(`${name}.g0.volume`);
        if (base === undefined) throw new Error("reads of the disk were not observed");
        return base;
      };
      const { BrowserKernel } = await import(parameters.browserKernelUrl) as typeof import("../../../host/web/src/browser-kernel-host");
      const root = await navigator.storage.getDirectory();
      const directory = await root.getDirectoryHandle(name, { create: true });
      let active: InstanceType<typeof BrowserKernel> | undefined;
      let clean = false;
      let inputClosed = false;
      try {
        const base = await directory.getFileHandle("base", { create: true });
        const response = await fetch(parameters.imageUrl);
        if (!response.ok || response.body === null) throw new Error("base download failed");
        await response.body.pipeTo(await base.createWritable());
        inputClosed = true;
        const kernelWasm = await (await fetch(parameters.kernelUrl)).arrayBuffer();
        active = new BrowserKernel({ kernelMaxPages: 1024, maxMemoryPages: 1024, memoryProfile: "constrained" });
        await active.initFromOpfsImage({ kernelWasm, vfsImageFile: base,
          experimentalResizablePersistenceName: name, persistentComputerName: name });
        const before = await statistics();
        const offset = 5 * 1024 * 1024 + 37;
        const length = 1024 * 1024 - 257;
        const actual = await active.readFileRangeFromVfs("/large", offset, length);
        if (actual?.length !== length || actual.some((byte, index) => byte !== (offset + index) % 251)) throw new Error("positioned file bytes changed");
        const after = await statistics();
        return { offset, length, bytes: after.bytes - before.bytes, calls: after.calls - before.calls,
          maxRequest: after.maxRequest, pages: await active.getKernelMemoryPages() };
      } finally {
        globalThis.Worker = NativeWorker;
        if (active !== undefined) {
          await active.destroy();
          clean = !active.hasUnconfirmedKernelQuiescence() && active.getPersistenceShutdownFailure() === null;
          if (!clean) throw new Error("positioned read kernel shutdown is unproven");
        }
        if (clean && inputClosed) {
          const overlay = await root.getDirectoryHandle("kandelo-persistent-overlay", { create: true });
          for await (const filename of overlay.keys()) {
            if (filename.startsWith(name + ".")) await overlay.removeEntry(filename, { recursive: true });
          }
          await root.removeEntry(name, { recursive: true });
        }
      }
    }, { imageUrl, kernelUrl,
      browserKernelUrl: new URL(`/@fs/${resolve(repository, "host/web/src/browser-kernel-host.ts")}`, baseURL).href,
      measuredWorkerUrl: new URL(`/@fs/${resolve(repository, "apps/browser-demos/test/fixtures/persistent-io-kernel-worker.ts")}?worker_file&type=module`, baseURL).href });
    await testInfo.attach("persistent-file-physical-reads", { body: JSON.stringify(measurement), contentType: "application/json" });
    expect(measurement.bytes).toBeGreaterThan(0);
    expect(measurement.bytes).toBeLessThan(measurement.length * 5);
    expect(measurement.maxRequest).toBeLessThanOrEqual(65536);
    expect(measurement.pages).toBeLessThanOrEqual(1024);
  } finally { rmSync(temporary, { recursive: true, force: true }); }
});

test(`an OPFS restart leaves the contents of files alone`, async ({ page, baseURL }, testInfo) => {
  test.setTimeout(240_000);
  const temporary = mkdtempSync(join(tmpdir(), "kandelo-browser-boot-io-"));
  const sizes = [512 * 1024, 32 * 1024 * 1024];
  try {
    const fixtures = [];
    for (const contentBytes of sizes) {
      const directory = join(temporary, String(contentBytes));
      mkdirSync(directory);
      const fixture = await persistentBaseFixture(directory, contentBytes);
      const url = new URL(`/boot-io-${contentBytes}.img`, baseURL).href;
      await page.route(url, route => route.fulfill({ body: readFileSync(fixture.path) }));
      fixtures.push({ url, contentBytes, guard: persistentColdPayloadRange(fixture.path, fixture.content) });
    }
    const kernelUrl = new URL("/boot-io-kernel.wasm", baseURL).href;
    const kernel = readFileSync(resolveBinary("kernel.wasm"));
    await page.route(kernelUrl, route => route.fulfill({ body: kernel }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const measurements = await page.evaluate(async ({ browserKernelUrl, measuredWorkerUrl, kernelUrl, fixtures }) => {
      const NativeWorker = globalThis.Worker;
      const workers: Worker[] = [];
      const name = `boot-io-${crypto.randomUUID()}`;
      globalThis.Worker = class extends NativeWorker {
        constructor(url: string | URL, options?: WorkerOptions) {
          const kernel = String(url).includes("browser-kernel-worker-entry");
          super(kernel ? measuredWorkerUrl : url, options);
          if (kernel) {
            workers.push(this);
            // The disk begins as a copy of the image.
            this.postMessage({ type: "kandelo-test-storage-guards", guards: fixtures.map(fixture => [`${name}-${fixture.contentBytes}.g0.volume`, fixture.guard]) });
          }
        }
      };
      const { BrowserKernel } = await import(browserKernelUrl) as typeof import("../../../host/web/src/browser-kernel-host");
      const root = await navigator.storage.getDirectory();
      const directory = await root.getDirectoryHandle(name, { create: true });
      const journals: string[] = [];
      let active: InstanceType<typeof BrowserKernel> | undefined;
      const measurements: Array<{ contentBytes: number; physicalBytes: number; bytes: number; calls: number; maxRequest: number; touchedPayload: boolean }> = [];
      try {
        const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
        for (const fixture of fixtures) {
          const filename = `${fixture.contentBytes}.base`;
          const file = await directory.getFileHandle(filename, { create: true });
          const writer = await file.createWritable();
          await writer.write(await (await fetch(fixture.url)).arrayBuffer());
          await writer.close();
          const journalName = `${name}-${fixture.contentBytes}`;
          journals.push(journalName);
          const boot = async (existing: boolean) => {
            active = new BrowserKernel({ kernelMaxPages: 1024, maxMemoryPages: 1024, memoryProfile: "constrained" });
            await active.initFromOpfsImage({ kernelWasm, vfsImageFile: file,
              experimentalResizablePersistenceName: journalName, persistentComputerName: journalName,
              requireExistingRootfsPersistence: existing });
            return active;
          };
          const first = await boot(false);
          await first.writeFileToVfs("/state", new TextEncoder().encode("persisted"), 0o640);
          await first.destroy();
          active = undefined;
          const second = await boot(true);
          if (new TextDecoder().decode((await second.readFileFromVfs("/state"))!) !== "persisted") throw new Error("journal recovery lost data");
          const worker = workers.at(-1);
          if (worker === undefined) throw new Error("kernel worker was not instrumented");
          const channel = new MessageChannel();
          const statistics = await new Promise<Array<[string, { bytes: number; calls: number; maxRequest: number; touchedPayload: boolean }]>>((resolve, reject) => {
            const timer = setTimeout(() => { channel.port1.close(); reject(new Error("storage probe did not respond")); }, 10_000);
            channel.port1.onmessage = event => { clearTimeout(timer); channel.port1.close(); resolve(event.data); };
            worker.postMessage({ type: "kandelo-test-storage-stats" }, [channel.port2]);
          });
          const recorded = new Map(statistics).get(`${journalName}.g0.volume`);
          if (recorded === undefined) throw new Error("no reads of the disk were observed");
          measurements.push({ contentBytes: fixture.contentBytes, physicalBytes: (await file.getFile()).size, ...recorded });
          await second.destroy();
          active = undefined;
        }
        return measurements;
      } finally {
        globalThis.Worker = NativeWorker;
        try { await active?.destroy(); }
        finally {
          const overlay = await root.getDirectoryHandle("kandelo-persistent-overlay", { create: true });
          for await (const filename of overlay.keys()) {
            if (journals.some(journal => filename.startsWith(journal + "."))) await overlay.removeEntry(filename, { recursive: true });
          }
          await root.removeEntry(name, { recursive: true });
        }
      }
    }, {
      browserKernelUrl: new URL(`/@fs/${resolve(repository, "host/web/src/browser-kernel-host.ts")}`, baseURL).href,
      measuredWorkerUrl: new URL(`/@fs/${resolve(repository, "apps/browser-demos/test/fixtures/persistent-io-kernel-worker.ts")}?worker_file&type=module`, baseURL).href,
      kernelUrl, fixtures,
    });
    const [small, large] = measurements;
    expect(small.bytes).toBeGreaterThan(0);
    expect(large.bytes).toBeGreaterThan(0);
    expect(large.bytes).toBeLessThan(large.physicalBytes / 4);
    expect(large.touchedPayload).toBe(false);
    expect(large.maxRequest).toBeLessThanOrEqual(65536);
    await testInfo.attach("persistent-boot-physical-reads", { body: JSON.stringify({ measurements }), contentType: "application/json" });
  } finally { rmSync(temporary, { recursive: true, force: true }); }
});
