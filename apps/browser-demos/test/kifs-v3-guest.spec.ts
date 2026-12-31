import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { buildKifsGuestFixture, capacityProgram, kifsGuestPath, kifsGuestSuccess } from "../../../host/test/fixtures/kifs-v3-guest";
import { readSavedShellPrograms, shellWorkloadCount, stagePartialShell } from "../../../host/test/fixtures/kifs-v3-shell";
import { expect } from "../playwright-test";
import { opfsTest as test } from "./support/opfs-page";

const repository = resolve(import.meta.dirname, "../../..");

test("boots a portable VFS image exported from a saved OPFS computer", async ({ page, baseURL }) => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-portable-opfs-"));
  try {
    const fixture = buildKifsGuestFixture(directory);
    const inputs = readSavedShellPrograms(capacityProgram);
    const imageUrl = new URL("/kifs-portable-source.kifs", baseURL).href;
    const kernelUrl = new URL("/kifs-portable-kernel.wasm", baseURL).href;
    const adapterUrl = new URL("/@fs/" + join(repository, "host/src/owner/browser/computer.ts"), baseURL).href;
    await page.route(imageUrl, route => route.fulfill({ body: fixture.image }));
    await page.route(kernelUrl, route => route.fulfill({ body: inputs.kernel }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const result = await page.evaluate(async ({ imageUrl, kernelUrl, adapterUrl, assets }) => {
      const { BrowserComputer, browserOptions, internals } = await import(adapterUrl);
      const root = await navigator.storage.getDirectory();
      const name = `portable-kifs-${crypto.randomUUID()}`;
      const file = await root.getFileHandle(name, { create: true });
      const portable = await root.getFileHandle(name + ".vfs", { create: true });
      const options = { memoryProfile: "constrained" };
      const source = new BrowserComputer(...browserOptions(options));
      const restored = new BrowserComputer(...browserOptions(options));
      const closedLazyAssets = assets.map(asset => ({ ...asset, bytes: Uint8Array.from(asset.bytes) }));
      try {
        await (await fetch(imageUrl)).body!.pipeTo(await file.createWritable());
        const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
        await internals(source).start({
          from: { file },
          kernel: kernelWasm,
          lazyFiles: { closedAssets: closedLazyAssets },
          savedComputer: { name },
        });
        await source.writeFileToVfs("/opt/captured", new Uint8Array([7]));
        await source.exportBootableImage(portable);
        await source.writeFileToVfs("/opt/captured", new Uint8Array([8]));
        await internals(restored).start({
          from: { file: portable },
          kernel: kernelWasm,
          lazyFiles: { closedAssets: closedLazyAssets },
        });
        const marker = await restored.readFileFromVfs("/opt/captured");
        const member = await restored.readFileFromVfs("/opt/deferred/member");
        return { marker: Array.from(marker ?? []), member: new TextDecoder().decode(member ?? undefined) };
      } finally {
        await Promise.all([source.destroy(), restored.destroy()]);
        await root.removeEntry(name + ".vfs");
        await root.removeEntry(name);
        const disks = await root.getDirectoryHandle("kandelo-persistent-overlay");
        for await (const entry of (disks as any).keys()) if (entry.startsWith(name)) await disks.removeEntry(entry);
      }
    }, { imageUrl, kernelUrl, adapterUrl,
      assets: fixture.assets.map(asset => ({ ...asset, bytes: Array.from(asset.bytes) })) });
    expect(result).toEqual({ marker: [7], member: "deferred KIFS guest file\n" });
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("preserves guest file and directory identities across namespace changes and restart on a saved OPFS computer", async ({ page, baseURL }, testInfo) => {
  test.setTimeout(120_000);
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-opfs-"));
  try {
    const fixture = buildKifsGuestFixture(directory);
    const inputs = readSavedShellPrograms(capacityProgram);
    const imageUrl = new URL("/kifs-v3-guest.kifs", baseURL).href;
    const kernelUrl = new URL("/kifs-v3-guest-kernel.wasm", baseURL).href;
    const adapterUrl = new URL("/@fs/" + join(repository, "host/src/owner/browser/computer.ts"), baseURL).href;
    await page.route(imageUrl, (route) => route.fulfill({ body: fixture.image }));
    await page.route(kernelUrl, (route) => route.fulfill({ body: inputs.kernel }));
    await page.goto(new URL("/trap-signal-test.html", baseURL).href);
    const result = await page.evaluate(async ({ imageUrl, kernelUrl, adapterUrl, program, assets }) => {
      const { BrowserComputer, internals } = await import(adapterUrl);
      const root = await navigator.storage.getDirectory();
      const name = `kifs-v3-guest-${crypto.randomUUID()}`;
      const file = await root.getFileHandle(name, { create: true });
      const writer = await file.createWritable();
      await writer.write(await (await fetch(imageUrl)).arrayBuffer());
      await writer.close();
      const kernelWasm = await (await fetch(kernelUrl)).arrayBuffer();
      const snapshot = await root.getFileHandle(name + "-snapshot", { create: true });
      const disk = (image: FileSystemFileHandle) => image === snapshot ? `${name}-copy` : name;
      const boot = async (volume: FileSystemFileHandle, ...args: string[]) => {
        const decoder = new TextDecoder();
        let output = "";
        const kernel = new BrowserComputer({
          onStdout: (_pid: number, bytes: Uint8Array) => { output += decoder.decode(bytes); },
          onStderr: (_pid: number, bytes: Uint8Array) => { output += decoder.decode(bytes); },
        }, {
          memoryProfile: "constrained",
        });
        try {
          await internals(kernel).start({
            from: { file: volume },
            kernel: kernelWasm,
            lazyFiles: { closedAssets: assets.map(asset => ({ ...asset, bytes: Uint8Array.from(asset.bytes) })) },
            savedComputer: { name: disk(volume) },
          });
          if (args[0] === "snapshot") {
            const exported = await internals(kernel).exportRootfsImageToFile(snapshot);
            const bytes = await internals(kernel).exportRootfsImage();
            const saved = new Uint8Array(await (await snapshot.getFile()).arrayBuffer());
            if (bytes.byteLength !== exported.length || saved.byteLength !== bytes.byteLength ||
                saved.some((byte, index) => byte !== bytes[index])) throw new Error("Snapshot contents differ");
          } else {
            const status = await (await kernel.spawn(program, [program, ...args], { uid: 0, gid: 0 })).exit;
            if (status !== 0) throw new Error(`Guest exited with ${status}: ${output}`);
          }
        } finally {
          await kernel.destroy();
        }
        const shutdown = kernel.getPersistenceShutdownFailure();
        if (shutdown !== null) throw new Error(shutdown);
        return output.trim();
      };
      try {
        const created = await boot(file, "create");
        const inode = created.match(/^KIFS v3 guest persisted inode ([0-9]+)$/m)?.[1];
        if (inode === undefined) throw new Error(`Missing guest inode from create run: ${created}`);
        await boot(file, "snapshot");
        return { created, inode, copy: await boot(snapshot, "verify", inode), reopened: await boot(file, "verify", inode) };
      } finally {
        await root.removeEntry(name + "-snapshot");
        await root.removeEntry(name);
        const disks = await root.getDirectoryHandle("kandelo-persistent-overlay");
        for await (const entry of (disks as any).keys()) if (entry.startsWith(name)) await disks.removeEntry(entry);
      }
    }, { imageUrl, kernelUrl, adapterUrl, program: kifsGuestPath,
      assets: fixture.assets.map(asset => ({ ...asset, bytes: Array.from(asset.bytes) })) });
    expect(result.created).toContain(kifsGuestSuccess);
    expect(result.created).toContain("KIFS v3 guest directory descriptors passed");
    expect(result.copy).toBe(result.reopened);
    expect(result.reopened).toBe(`KIFS v3 guest verified attributes of linked inode ${result.inode}`);
    await testInfo.attach("KIFS v3 OPFS guest", {
      body: JSON.stringify({ imageSha256: fixture.sha256, imageBytes: fixture.image.length, inode: result.inode }),
      contentType: "application/json",
    });
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("creates small files on a 1 GiB staged package shell and reopens it", async ({ page, baseURL }, testInfo) => {
  const count = shellWorkloadCount();
  test.skip(count === undefined, "Set KANDELO_KIFS_SHELL_ENTRIES and build the partial shell to run the storage workload");
  test.setTimeout(40 * 60_000);
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-shell-"));
  try {
    const fixture = stagePartialShell(directory);
    const inputs = readSavedShellPrograms(capacityProgram);
    const image = readFileSync(fixture.path);
    const url = (path: string) => new URL(path, baseURL).href;
    await page.route(url("/staged-shell.kifs"), route => route.fulfill({ body: image }));
    await page.route(url("/capacity.wasm"), route => route.fulfill({ body: inputs.guest }));
    await page.route(url("/capacity-kernel.wasm"), route => route.fulfill({ body: inputs.kernel }));
    await page.goto(url("/trap-signal-test.html"));
    const result = await page.evaluate(async ({ adapterUrl, count }) => {
      const { BrowserComputer, internals } = await import(adapterUrl);
      const root = await navigator.storage.getDirectory();
      const name = `kifs-shell-${crypto.randomUUID()}`;
      const file = await root.getFileHandle(name, { create: true });
      const snapshot = await root.getFileHandle(name + "-snapshot", { create: true });
      try {
        await (await fetch("/staged-shell.kifs")).body!.pipeTo(await file.createWritable());
        const kernelWasm = await (await fetch("/capacity-kernel.wasm")).arrayBuffer();
        const program = await (await fetch("/capacity.wasm")).arrayBuffer();
        const rounds = [];
        let checkpoint;
        for (const round of ["create", "restart", "snapshot"]) {
          const initial = round === "create";
          const volume = round === "snapshot" ? snapshot : file;
          let output = "";
          const decoder = new TextDecoder();
          const write = (bytes: Uint8Array) => { output += decoder.decode(bytes); };
          const host = new BrowserComputer({ onStdout: (_pid: number, data: Uint8Array) => write(data), onStderr: (_pid: number, data: Uint8Array) => write(data) }, { memoryProfile: "constrained" });
          try {
            const start = performance.now();
            await host.start({
              from: { file: volume },
              kernel: kernelWasm,
              savedComputer: { name: round === "snapshot" ? `${name}-copy` : name },
            });
            const bootMs = performance.now() - start;
            const bootPages = await internals(host).getKernelMemoryPages();
            if (round === "restart") {
              const started = performance.now();
              const exported = await internals(host).exportRootfsImageToFile(snapshot);
              checkpoint = { bytes: exported.length, imageSha256: exported.imageSha256,
                compactMs: performance.now() - started, pages: await internals(host).getKernelMemoryPages() };
            }
            const running = performance.now();
            const last = `/home/capacity-test/entry-${String(count - 1).padStart(8, "0")}`;
            const status = initial
              ? await (await host.spawn(program, ["kifs-capacity", "entries", "/home", String(count)], { uid: 0, gid: 0 })).exit
              : await (await host.spawn("/bin/bash", ["bash", "--noprofile", "--norc", "-c",
                'test -s "$1" && test -s /home/capacity-test/entry-00000000 && echo restart-passed', "bash", last])).exit;
            if (status !== 0) throw new Error(`Guest exited ${status}: ${output}`);
            rounds.push({ round, output, bootMs, bootPages, workloadMs: performance.now() - running,
              finalPages: await internals(host).getKernelMemoryPages() });
          } finally {
            await host.destroy();
          }
          const failure = host.getPersistenceShutdownFailure();
          if (failure !== null) throw new Error(failure);
        }
        return { rounds, checkpoint };
      } finally {
        await root.removeEntry(name + "-snapshot");
        await root.removeEntry(name);
        const disks = await root.getDirectoryHandle("kandelo-persistent-overlay");
        for await (const entry of (disks as any).keys()) if (entry.startsWith(name)) await disks.removeEntry(entry);
      }
    }, { adapterUrl: url("/@fs/" + join(repository, "host/src/owner/browser/computer.ts")), count: count! });
    expect(result.rounds[0]!.output).toContain(`capacity entries=${count} `);
    expect(result.rounds[1]!.output).toContain("restart-passed");
    expect(result.rounds[2]!.output).toContain("restart-passed");
    console.info("KIFS shell capacity " + JSON.stringify({ source: fixture.source, startingBytes: image.length, ...result }));
    await testInfo.attach("KIFS shell capacity", {
      body: JSON.stringify({ source: fixture.source, startingBytes: image.length, ...result }), contentType: "application/json",
    });
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
