import {
  closeSync, existsSync, ftruncateSync, mkdtempSync, openSync, readFileSync,
  rmSync, statSync, writeSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { createServer } from "node:http";
import { once } from "node:events";
import type { AddressInfo } from "node:net";
import { createHash } from "node:crypto";

import { zipSync } from "fflate";
import { describe, expect, it } from "vitest";

import { tryResolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";
import { parseZipCentralDirectory } from "../src/vfs/zip";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, "../..");
const kernelPath = tryResolveBinary("kernel.wasm");
const blockForeverPath = join(repoRoot, "examples/block-forever.wasm");
const spawnSmokePath = join(repoRoot, "examples/spawn-smoke.wasm");
const wasiHelloPath = join(here, "fixtures/wasi-hello.wasm");
const haveKernel = kernelPath !== null;
const haveBlockForever = existsSync(blockForeverPath);
const haveSpawnSmoke = existsSync(spawnSmokePath);
const haveWasiHello = existsSync(wasiHelloPath);
const largeImageFixture = process.env.KANDELO_LARGE_VFSI_FIXTURE;

/**
 * The exported container's deferred files, read through the reader that
 * understands the description the KERNEL writes.
 *
 * `export_container_read` declares no `KLZY` section on purpose: the body's own
 * `SDEF` is the one description of its deferred files, and it is what
 * `load_image_inner` reads. The TypeScript filesystem's own lazy export reads
 * the host-side lazy trailer instead, so it reported an image the kernel loads
 * perfectly as having no lazy files at all. That blindness belonged to the
 * reader, not to the artifact, which is why this asks the image module -- the
 * same `sm_lazy_entries` an image builder asks -- and why each of these tests
 * also reboots a kernel from the very bytes it just asserted on.
 */
function exportedLazyFiles(
  image: Uint8Array,
): { path: string; url: string; size: number }[] {
  const fs = KandeloImageFs.create();
  fs.loadImage(image);
  return fs.lazyEntries().files.map((file) => ({
    path: file.path,
    url: file.uri,
    size: file.size,
  }));
}

function asArrayBuffer(bytes: Uint8Array): ArrayBuffer {
  return bytes.buffer.slice(
    bytes.byteOffset,
    bytes.byteOffset + bytes.byteLength,
  ) as ArrayBuffer;
}

function writeFile(
  fs: KandeloImageFs,
  path: string,
  bytes: Uint8Array,
  mode = 0o644,
): void {
  fs.writeFile(path, bytes, mode);
}

function readFile(fs: KandeloImageFs, path: string): Uint8Array {
  return fs.readFile(path);
}

/**
 * Read an exported image back, through the reader that understands what the
 * kernel WROTE, including its deferred half.
 */
function readBack(image: Uint8Array): KandeloImageFs {
  const fs = KandeloImageFs.create();
  fs.loadImage(image);
  return fs;
}

/**
 * A base image built by the PRODUCER that writes the description the kernel
 * reads.
 *
 * A deferred file needs its address in the image (`SDEF`): a kernel that
 * learns only that `/opt/lazy-tool` is deferred and 123,456 bytes long cannot
 * export an address it was never told, so a fixture without one would assert
 * the kernel's honesty about a gap in its input rather than its fidelity to
 * its input.
 *
 * Every image the project builds carries the addresses, because the image
 * builders write them through this module. So this is the fixture that
 * matches what boots, not a convenience.
 */
async function createRootfs(): Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.setImageCapacity(8 * 1024 * 1024);
  fs.mkdir("/var", 0o755);
  fs.mkdir("/var/lib", 0o755);
  // The module does not create a deferred file's parents.
  fs.mkdir("/opt", 0o755);
  fs.writeFile(
    "/var/lib/persisted-state",
    new TextEncoder().encode("survives reboot\n"),
    0o640,
  );
  fs.registerLazyFile(
    "/opt/lazy-tool",
    "https://packages.example.test/lazy-tool.wasm",
    123_456,
    0o755,
  );
  return fs.saveImage();
}

async function createExecutableRootfs(
  path: string,
  program: Uint8Array,
): Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.mkdir("/bin", 0o755);
  fs.mkdir("/etc", 0o755);
  fs.mkdir("/etc/kandelo", 0o755);
  writeFile(fs, path, program, 0o755);
  writeFile(
    fs,
    "/etc/kandelo/experimental-terminal-session.json",
    new TextEncoder().encode(JSON.stringify({
      kind: "kandelo-experimental-terminal-session",
      version: 1,
      initial: {
        path,
        argv: ["wasi-hello"],
        uid: 0,
        gid: 0,
      },
    })),
  );
  return fs.saveImage();
}

describe("NodeKernelHost rootfs export contract", () => {
  it.skipIf(!haveKernel)("reads generated procfs through namespace inspection", async () => {
    const host = new NodeKernelHost({ rootfsImage: await createRootfs() });
    try {
      await host.init(asArrayBuffer(new Uint8Array(readFileSync(kernelPath!))));
      const report = await host.readFileFromVfs("/proc/kandelo/fs_memory");
      const text = new TextDecoder().decode(report!);
      expect(text).toMatch(/^version 1\nunits admission_credits\nlifetime kernel\n/);
      expect(text).toMatch(/namespace live=\d+/);
      expect(text).toMatch(/journal_writeback live=\d+/);
      const mounts = await host.readFileFromVfs("/proc/self/mounts");
      expect(mounts?.length).toBeGreaterThan(20);
      await expect(host.readFileRangeFromVfs("/proc/self/mounts", 7, 13)).resolves.toEqual(mounts!.slice(7, 20));
      await expect(host.readFileFromVfs("/proc/kandelo/absent")).resolves.toBeNull();
    } finally {
      await host.destroy();
    }
  });

  it.skipIf(!haveKernel || !largeImageFixture)("exports and reboots a physical >4 GiB dense VFSI body", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-large-node-export-"));
    const snapshotPath = join(directory, "snapshot.vfs");
    const journalPath = join(directory, "large.journal");
    const kernel = asArrayBuffer(new Uint8Array(readFileSync(kernelPath!)));
    const boot = async (
      imagePath: string,
      integrity?: Awaited<ReturnType<NodeKernelHost["exportRootfsImageToFile"]>>,
      journal?: { path: string; requireExisting: boolean },
    ) => {
      const host = new NodeKernelHost({
        rootfsImageFile: imagePath,
        rootfsImageIntegrity: integrity,
        experimentalResizablePersistencePath: journal?.path,
        requireExistingRootfsPersistence: journal?.requireExisting,
      });
      try {
        await host.init(kernel);
        return host;
      } catch (error) {
        await host.destroy();
        throw error;
      }
    };
    try {
      const rssBefore = process.memoryUsage.rss();
      const first = await boot(largeImageFixture!, undefined, { path: journalPath, requireExisting: false });
      let integrity: Awaited<ReturnType<NodeKernelHost["exportRootfsImageToFile"]>>;
      try {
        expect((await first.statVfsPath("/large"))?.size).toBe(2 ** 32 - 16 * 1024 * 1024);
        const { exit } = await first.spawnFromVfs("/bin/persistence-overwrite", ["persistence-overwrite", "verify-large-tail"]);
        expect(await exit).toBe(0);
        const changed = await first.spawnFromVfs("/bin/persistence-overwrite", ["persistence-overwrite", "sync"]);
        expect(await changed.exit).toBe(0);
      } finally {
        await first.destroy();
      }
      const recovered = await boot(largeImageFixture!, undefined, { path: journalPath, requireExisting: true });
      try {
        expect(new TextDecoder().decode((await recovered.readFileFromVfs("/state"))!)).toBe("XYfore\n");
        integrity = await recovered.exportRootfsImageToFile(snapshotPath);
        expect(integrity.length).toBeGreaterThan(2 ** 32);
        expect(statSync(snapshotPath).size).toBe(integrity.length);
        expect(process.memoryUsage.rss() - rssBefore).toBeLessThan(1024 * 1024 * 1024);
      } finally {
        await recovered.destroy();
      }
      const rebooted = await boot(snapshotPath, integrity);
      try {
        expect((await rebooted.statVfsPath("/large"))?.size).toBe(2 ** 32 - 16 * 1024 * 1024);
        const { exit } = await rebooted.spawnFromVfs("/bin/persistence-overwrite", ["persistence-overwrite", "verify-large-tail"]);
        expect(await exit).toBe(0);
        expect(new TextDecoder().decode((await rebooted.readFileFromVfs("/state"))!)).toBe("XYfore\n");
      } finally {
        await rebooted.destroy();
      }
      const changed = openSync(snapshotPath, "r+");
      try {
        writeSync(changed, Uint8Array.of(0xff), 0, 1, 2 ** 32 + 1024);
      } finally {
        closeSync(changed);
      }
      const damaged = new NodeKernelHost({ rootfsImageFile: snapshotPath, rootfsImageIntegrity: integrity });
      try {
        await expect(damaged.init(kernel)).rejects.toThrow("rootfs image file is damaged");
      } finally {
        await damaged.destroy();
      }
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  }, 1_200_000);

  it.skipIf(!haveKernel)("boots a physical >4 GiB VFSI file and recovers guest writes", async () => {
    const original = await createRootfs();
    const originalBodyLength = new DataView(
      original.buffer,
      original.byteOffset,
      original.byteLength,
    ).getUint32(12, true);
    const body = original.subarray(16, 16 + originalBodyLength);
    const trailer = original.subarray(16 + originalBodyLength);
    const bodyLength = 2 ** 32 + 4096;
    const header = new Uint8Array(24);
    header.set(original.subarray(0, 12));
    const headerView = new DataView(header.buffer);
    headerView.setUint32(4, 2, true);
    headerView.setUint32(12, 24, true);
    headerView.setBigUint64(16, BigInt(bodyLength), true);
    const directory = mkdtempSync(join(tmpdir(), "kandelo-large-node-image-"));
    const imagePath = join(directory, "large.vfs");
    const journalPath = join(directory, "large.journal");
    const snapshotPath = join(directory, "snapshot.vfs");
    try {
      const file = openSync(imagePath, "wx+");
      try {
        const writeAt = (bytes: Uint8Array, offset: number) => {
          let written = 0;
          while (written < bytes.length) {
            const count = writeSync(file, bytes, written, bytes.length - written, offset + written);
            if (count <= 0) throw new Error("short physical image write");
            written += count;
          }
        };
        writeAt(header, 0);
        writeAt(body, header.length);
        writeAt(trailer, header.length + bodyLength);
        ftruncateSync(file, header.length + bodyLength + trailer.length);
      } finally {
        closeSync(file);
      }
      const kernel = asArrayBuffer(new Uint8Array(readFileSync(kernelPath!)));
      const first = new NodeKernelHost({
        rootfsImageFile: imagePath,
        experimentalResizablePersistencePath: journalPath,
      });
      let integrity: Awaited<ReturnType<NodeKernelHost["exportRootfsImageToFile"]>>;
      try {
        const rssBefore = process.memoryUsage.rss();
        await first.init(kernel);
        expect(process.memoryUsage.rss() - rssBefore).toBeLessThan(1024 * 1024 * 1024);
        expect(new TextDecoder().decode(
          (await first.readFileFromVfs("/var/lib/persisted-state"))!,
        )).toBe("survives reboot\n");
        await first.writeFileToVfs(
          "/var/lib/persisted-state",
          new TextEncoder().encode("large-backed\n"),
        );
      } finally {
        await first.destroy();
      }
      const recovered = new NodeKernelHost({
        rootfsImageFile: imagePath,
        experimentalResizablePersistencePath: journalPath,
        requireExistingRootfsPersistence: true,
      });
      try {
        await recovered.init(kernel);
        expect(new TextDecoder().decode(
          (await recovered.readFileFromVfs("/var/lib/persisted-state"))!,
        )).toBe("large-backed\n");
        integrity = await recovered.exportRootfsImageToFile(snapshotPath);
        expect(integrity.length).toBeLessThan(64 * 1024 * 1024);
      } finally {
        await recovered.destroy();
      }
      const rebooted = new NodeKernelHost({
        rootfsImageFile: snapshotPath,
        rootfsImageIntegrity: integrity,
      });
      try {
        await rebooted.init(kernel);
        expect(new TextDecoder().decode(
          (await rebooted.readFileFromVfs("/var/lib/persisted-state"))!,
        )).toBe("large-backed\n");
      } finally {
        await rebooted.destroy();
      }
      const changed = openSync(snapshotPath, "r+");
      try {
        writeSync(changed, Uint8Array.of(0), 0, 1, 0);
      } finally {
        closeSync(changed);
      }
      const damaged = new NodeKernelHost({
        rootfsImageFile: snapshotPath,
        rootfsImageIntegrity: integrity,
      });
      try {
        await expect(damaged.init(kernel)).rejects.toThrow("rootfs image file is damaged");
      } finally {
        await damaged.destroy();
      }
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  }, 180_000);
  it("rejects export before initialization without starting a worker", async () => {
    const host = new NodeKernelHost({ rootfsImage: new Uint8Array() });
    await expect(host.readFileFromVfs("/missing")).rejects.toThrow(
      "VFS read requires an initialized kernel",
    );
    await expect(
      host.writeFileToVfs("/tmp/file", new Uint8Array([1])),
    ).rejects.toThrow("VFS write requires an initialized kernel");
    await expect(host.exportRootfsImage()).rejects.toThrow(
      "rootfs export requires an initialized kernel",
    );
    await expect(host.destroy()).resolves.toBeUndefined();
  });

  it.skipIf(!haveKernel)(
    "rejects a host-filesystem kernel because it has no VFS image",
    async () => {
      const host = new NodeKernelHost();
      try {
        await host.init(asArrayBuffer(new Uint8Array(readFileSync(kernelPath!))));
        await expect(host.readFileFromVfs("/missing")).resolves.toBeNull();
        await expect(
          host.writeFileToVfs("/tmp/file", new Uint8Array([1])),
        ).rejects.toThrow("VFS is not initialized");
        await expect(host.exportRootfsImage()).rejects.toThrow(
          "rootfs export requires a VFS-backed kernel",
        );
      } finally {
        await host.destroy();
      }
    },
  );

  it.skipIf(!haveKernel)(
    "transfers exact bytes, preserves lazy descriptors, and reboots from the export",
    async () => {
      const kernel = new Uint8Array(readFileSync(kernelPath!));
      const initialImage = await createRootfs();
      const first = new NodeKernelHost({ rootfsImage: initialImage });
      let exported: Uint8Array;
      try {
        await first.init(asArrayBuffer(kernel));
        const source = Buffer.from([0, 9, 8, 7, 6, 0]);
        await first.writeFileToVfs("/var/lib/ingested", source.subarray(1, -1), 0o620);
        await expect(
          first.readFileFromVfs("/var/lib/ingested"),
        ).resolves.toEqual(Uint8Array.of(9, 8, 7, 6));
        expect([...source]).toEqual([0, 9, 8, 7, 6, 0]);
        exported = await first.exportRootfsImage();
      } finally {
        await first.destroy();
      }

      expect(exported).toBeInstanceOf(Uint8Array);
      const restored = readBack(exported);
      expect(new TextDecoder().decode(
        readFile(restored, "/var/lib/persisted-state"),
      )).toBe("survives reboot\n");
      expect(restored.stat("/var/lib/persisted-state").mode & 0o7777).toBe(0o640);
      expect(readFile(restored, "/var/lib/ingested")).toEqual(
        new Uint8Array([9, 8, 7, 6]),
      );
      expect(restored.stat("/var/lib/ingested").mode & 0o7777).toBe(0o620);
      expect(exportedLazyFiles(exported)).toEqual([{
        path: "/opt/lazy-tool",
        url: "https://packages.example.test/lazy-tool.wasm",
        size: 123_456,
      }]);

      const rebooted = new NodeKernelHost({ rootfsImage: exported });
      try {
        await rebooted.init(asArrayBuffer(kernel));
        const afterReboot = await rebooted.exportRootfsImage();
        const afterRebootFs = readBack(afterReboot);
        expect(new TextDecoder().decode(
          readFile(afterRebootFs, "/var/lib/persisted-state"),
        )).toBe("survives reboot\n");
        expect(exportedLazyFiles(afterReboot)).toEqual([{
          path: "/opt/lazy-tool",
          url: "https://packages.example.test/lazy-tool.wasm",
          size: 123_456,
        }]);
      } finally {
        await rebooted.destroy();
      }
    },
  );

  it.skipIf(!haveKernel || !haveBlockForever || !haveWasiHello)(
    "exports a bootable image while a process is alive and resolves lazy files and archives from the original location",
    async () => {
      const directory = mkdtempSync(join(tmpdir(), "kandelo-live-export-"));
      const payload = Buffer.from("lazy asset from the original image\n");
      const archive = zipSync({ "recipe.txt": payload });
      const requests: string[] = [];
      const server = createServer((request, response) => {
        requests.push(request.url ?? "");
        switch (request.url) {
          case "/original/assets/payload":
            response.end(payload);
            break;
          case "/original/assets/recipes.zip":
            response.end(archive);
            break;
          default:
            response.writeHead(404).end();
        }
      });
      server.listen(0, "127.0.0.1");
      await once(server, "listening");
      const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
      const source = KandeloImageFs.create();
      source.mkdir("/bin", 0o755);
      source.mkdir("/state", 0o755);
      source.mkdir("/opt", 0o755);
      source.writeFile("/bin/wasi-hello", readFileSync(wasiHelloPath), 0o755);
      source.registerLazyFile("/opt/deferred", "assets/payload", payload.length, 0o644,
        createHash("sha256").update(payload).digest("hex"));
      source.registerLazyArchive({
        url: "assets/recipes.zip",
        mountPrefix: "/opt/recipes",
        entries: parseZipCentralDirectory(archive),
        integrity: { bytes: archive.length, sha256: createHash("sha256").update(archive).digest("hex") },
      });
      const path = join(directory, "relocated.kandelo-disk");
      const kernel = asArrayBuffer(readFileSync(kernelPath!));
      const program = asArrayBuffer(readFileSync(blockForeverPath));
      const host = new NodeKernelHost({
        rootfsImage: await source.saveImage(),
        rootfsLazyUrlBase: `${origin}/original/`,
      });
      let restored: NodeKernelHost | undefined;
      try {
        await host.init(kernel);
        const started = Promise.withResolvers<number>();
        const exit = host.spawn(program, ["block-forever"], { onStarted: started.resolve });
        let exited = false;
        void exit.then(() => { exited = true; });
        const pid = await Promise.race([started.promise, exit.then(() => { throw new Error("guest exited before start"); })]);
        await host.writeFileToVfs("/state/live", new Uint8Array([1]));
        const result = await host.exportBootableImage(path);
        expect(result.imageSha256).toBe(createHash("sha256").update(readFileSync(path)).digest("hex"));
        expect(exited).toBe(false);
        expect(requests).toEqual([]);
        await host.writeFileToVfs("/state/live", new Uint8Array([2]));
        await expect(host.exportBootableImage(path)).rejects.toThrow(/EEXIST/);
        let restoredOutput = "";
        restored = new NodeKernelHost({
          rootfsImageFile: path,
          rootfsLazyUrlBase: `${origin}/new/`,
          onStdout: (_pid, bytes) => { restoredOutput += new TextDecoder().decode(bytes); },
        });
        await restored.init(kernel);
        const guest = await restored.spawnFromVfs("/bin/wasi-hello", ["wasi-hello"]);
        await expect(guest.exit).resolves.toBe(0);
        expect(restoredOutput).toBe("Hello from WASI\n");
        await expect(restored.readFileFromVfs("/state/live")).resolves.toEqual(new Uint8Array([1]));
        const lazyBytes = await restored.readFileFromVfs("/opt/deferred");
        expect(Buffer.from(lazyBytes ?? [])).toEqual(payload);
        const archiveBytes = await restored.readFileFromVfs("/opt/recipes/recipe.txt");
        expect(Buffer.from(archiveBytes ?? [])).toEqual(payload);
        expect(new Set(requests)).toEqual(new Set(["/original/assets/payload", "/original/assets/recipes.zip"]));
        await host.terminateProcess(pid, 143);
        await expect(exit).resolves.toBe(143);
      } finally {
        await Promise.all([host.destroy(), restored?.destroy()]);
        server.close();
        rmSync(directory, { recursive: true, force: true });
      }
    },
  );

  it.skipIf(!haveKernel || !haveBlockForever)(
    "rejects live and tearing-down processes without racing a snapshot",
    async () => {
      const kernel = new Uint8Array(readFileSync(kernelPath!));
      const program = new Uint8Array(readFileSync(blockForeverPath));
      const host = new NodeKernelHost({ rootfsImage: await createRootfs() });
      try {
        await host.init(asArrayBuffer(kernel));
        let startedPid = -1;
        const exit = host.spawn(asArrayBuffer(program), ["block-forever"], {
          onStarted: (pid) => {
            startedPid = pid;
          },
        });
        for (let tries = 0; startedPid < 0 && tries < 100; tries += 1) {
          await new Promise((resolve) => setTimeout(resolve, 10));
        }
        expect(startedPid).toBeGreaterThan(0);

        await expect(host.exportRootfsImage()).rejects.toThrow(
          "no live or tearing-down processes",
        );

        const terminating = host.terminateProcess(startedPid, 143);
        await expect(host.exportRootfsImage()).rejects.toThrow(
          "no live or tearing-down processes",
        );
        await terminating;
        await expect(exit).resolves.toBe(143);
        await expect(host.exportRootfsImage()).resolves.toBeInstanceOf(Uint8Array);
      } finally {
        await host.destroy();
      }
    },
  );

  it.skipIf(!haveKernel || !haveSpawnSmoke || !haveWasiHello)(
    "uses worker-owned VFS bytes without resolving an ambient executable",
    async () => {
      const kernel = new Uint8Array(readFileSync(kernelPath!));
      const spawnSmoke = new Uint8Array(readFileSync(spawnSmokePath));
      const programSource = new Uint8Array(readFileSync(wasiHelloPath));
      const rootfs = await createExecutableRootfs(
        "/bin/exact-tool",
        programSource,
      );
      let stdout = "";
      let lazyDownloads = 0;
      const host = new NodeKernelHost({
        rootfsImage: rootfs,
        onLazyDownload: () => {
          lazyDownloads += 1;
        },
        onStdout: (_pid, bytes) => {
          stdout += new TextDecoder().decode(bytes);
        },
      });
      try {
        await host.init(asArrayBuffer(kernel));
        // The host copied the exact generation during init. Later caller
        // replacement must not affect sequential reuse, and each overlapping
        // launch must receive an independently transferable copy.
        programSource.fill(0);
        for (let invocation = 0; invocation < 2; invocation += 1) {
          await expect(host.spawn(
            asArrayBuffer(spawnSmoke),
            ["spawn-smoke", "/bin/exact-tool"],
          )).resolves.toBe(0);
        }
        await expect(Promise.all([
          host.spawn(
            asArrayBuffer(spawnSmoke),
            ["spawn-smoke", "/bin/exact-tool"],
          ),
          host.spawn(
            asArrayBuffer(spawnSmoke),
            ["spawn-smoke", "/bin/exact-tool"],
          ),
        ])).resolves.toEqual([0, 0]);
        expect(stdout.match(/Hello from WASI\n/g)).toHaveLength(4);
        expect(stdout.match(/OK\n/g)).toHaveLength(4);
        expect(lazyDownloads).toBe(0);
      } finally {
        await host.destroy();
      }
    },
  );

  it.skipIf(!haveKernel)(
    "exports a faithful image from the in-kernel overlay tree",
    async () => {
      const kernel = new Uint8Array(readFileSync(kernelPath!));

      // Base image: an untouched base file, a base file we will overwrite via
      // copy-on-write, a base symlink, and a lazy per-file descriptor.
      const base = KandeloImageFs.create();
      base.setImageCapacity(8 * 1024 * 1024);
      base.mkdir("/var", 0o755);
      base.mkdir("/var/lib", 0o755);
      base.mkdir("/opt", 0o755);
      base.writeFile(
        "/var/lib/persisted-state",
        new TextEncoder().encode("survives reboot\n"),
        0o640,
      );
      base.writeFile(
        "/var/lib/base-to-overwrite",
        new TextEncoder().encode("original bytes\n"),
        0o644,
      );
      base.symlink("persisted-state", "/var/lib/link");
      base.registerLazyFile(
        "/opt/lazy-tool",
        "https://packages.example.test/lazy-tool.wasm",
        4242,
        0o755,
      );
      const baseImage = await base.saveImage();

      const created = new Uint8Array([9, 8, 7, 6]);
      let exported: Uint8Array;
      const host = new NodeKernelHost({ rootfsImage: baseImage });
      try {
        await host.init(asArrayBuffer(kernel));

        await host.writeFileToVfs("/var/lib/ingested", created, 0o620);
        await host.writeFileToVfs(
          "/var/lib/base-to-overwrite",
          new TextEncoder().encode("copy-on-written\n"),
          0o600,
        );

        exported = await host.exportRootfsImage();
      } finally {
        await host.destroy();
      }

      // The exported image round-trips through the normal loader.
      const restored = readBack(exported);

      // Untouched base file: bytes and mode preserved.
      expect(new TextDecoder().decode(
        readFile(restored, "/var/lib/persisted-state"),
      )).toBe("survives reboot\n");
      expect(restored.stat("/var/lib/persisted-state").mode & 0o7777).toBe(0o640);

      // Copy-on-written base file: overlay bytes and mode win.
      expect(new TextDecoder().decode(
        readFile(restored, "/var/lib/base-to-overwrite"),
      )).toBe("copy-on-written\n");
      expect(restored.stat("/var/lib/base-to-overwrite").mode & 0o7777).toBe(0o600);

      // Runtime-created file: bytes and mode preserved.
      expect(readFile(restored, "/var/lib/ingested")).toEqual(created);
      expect(restored.stat("/var/lib/ingested").mode & 0o7777).toBe(0o620);

      // Base symlink preserved (target, not the resolved file).
      expect(restored.readlink("/var/lib/link")).toBe("persisted-state");

      // Lazy per-file descriptor preserved without being force-materialized
      // (its URL lives only in the base image, never in the overlay).
      expect(exportedLazyFiles(exported)).toEqual([{
        path: "/opt/lazy-tool",
        url: "https://packages.example.test/lazy-tool.wasm",
        size: 4242,
      }]);

      // Rebooting from the exported image and re-exporting is idempotent.
      const rebooted = new NodeKernelHost({ rootfsImage: exported });
      try {
        await rebooted.init(asArrayBuffer(kernel));
        const again = await rebooted.exportRootfsImage();
        const againFs = readBack(again);
        expect(new TextDecoder().decode(
          readFile(againFs, "/var/lib/base-to-overwrite"),
        )).toBe("copy-on-written\n");
        expect(readFile(againFs, "/var/lib/ingested")).toEqual(created);
        expect(againFs.readlink("/var/lib/link")).toBe("persisted-state");
        expect(exportedLazyFiles(again)).toEqual([{
          path: "/opt/lazy-tool",
          url: "https://packages.example.test/lazy-tool.wasm",
          size: 4242,
        }]);
      } finally {
        await rebooted.destroy();
      }
    },
  );

  it.skipIf(!haveKernel || !haveWasiHello)(
    "spawns an executable by path from the existing worker-owned rootfs",
    async () => {
      const kernel = new Uint8Array(readFileSync(kernelPath!));
      const rootfs = await createExecutableRootfs(
        "/bin/wasi-hello",
        new Uint8Array(readFileSync(wasiHelloPath)),
      );
      let stdout = "";
      const host = new NodeKernelHost({
        rootfsImage: rootfs,
        onStdout: (_pid, bytes) => {
          stdout += new TextDecoder().decode(bytes);
        },
      });
      try {
        await host.init(asArrayBuffer(kernel));
        const terminalConfig = await host.readFileFromVfs(
          "/etc/kandelo/experimental-terminal-session.json",
        );
        expect(terminalConfig).not.toBeNull();
        expect(JSON.parse(new TextDecoder().decode(terminalConfig!))).toEqual({
          kind: "kandelo-experimental-terminal-session",
          version: 1,
          initial: {
            path: "/bin/wasi-hello",
            argv: ["wasi-hello"],
            uid: 0,
            gid: 0,
          },
        });
        await expect(host.readFileFromVfs("/missing")).resolves.toBeNull();
        const { pid, exit } = await host.spawnFromVfs(
          "/bin/wasi-hello",
          ["wasi-hello"],
        );
        expect(pid).toBeGreaterThan(0);
        await expect(exit).resolves.toBe(0);
        expect(stdout).toBe("Hello from WASI\n");
        await expect(
          host.spawnFromVfs("/bin/missing", ["missing"]),
        ).rejects.toThrow("ENOENT: /bin/missing");
      } finally {
        await host.destroy();
      }
    },
  );
});
