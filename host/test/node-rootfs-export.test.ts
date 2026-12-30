import {
  closeSync, existsSync, mkdtempSync, openSync, readFileSync,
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
import { ERRNO } from "../src/generated/abi";
import { NodeKernelHost, type NodeImageSource, internals } from "../src/node-kernel-host";
import { parseZipCentralDirectory } from "../../images/vfs/lib/zip";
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

/**
 * The exported image's deferred files as the image module reads them, which is
 * how an image builder sees them. Each of these tests also boots a kernel from
 * the bytes it asserted on.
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
 * A deferred file needs its address in the image: a kernel that
 * learns only that `/opt/lazy-tool` is deferred and 123,456 bytes long cannot
 * export an address it was never told, so a fixture without one would assert
 * the kernel's honesty about a gap in its input rather than its fidelity to
 * its input.
 *
 * Every image the project builds carries the addresses, because the image
 * builders write them through this module. So this is the fixture that
 * matches what boots, not a convenience.
 */
function createRootfsTree(): KandeloImageFs {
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
  return fs;
}

async function createRootfs(): Promise<Uint8Array> {
  return createRootfsTree().saveImage();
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
    const host = new NodeKernelHost();
    try {
      await host.start({
        from: await createRootfs(),
        kernel: asArrayBuffer(new Uint8Array(readFileSync(kernelPath!))),
      });
      const report = await host.readFileFromVfs("/proc/kandelo/fs_memory");
      const text = new TextDecoder().decode(report!);
      expect(text).toMatch(/^version 1\nunits admission_credits\nlifetime kernel\n/);
      expect(text).toMatch(/namespace live=\d+/);
      expect(text).toMatch(/io_writeback live=\d+/);
      const mounts = await host.readFileFromVfs("/proc/self/mounts");
      expect(mounts?.length).toBeGreaterThan(20);
      await expect(internals(host).readFileRangeFromVfs("/proc/self/mounts", 7, 13)).resolves.toEqual(mounts!.slice(7, 20));
      await expect(host.readFileFromVfs("/proc/kandelo/absent")).resolves.toBeNull();
    } finally {
      await host.destroy();
    }
  });

  it.skipIf(!haveKernel)("checks an exported file against the digest that its export gave", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-export-digest-"));
    const path = join(directory, "snapshot.kandelo-disk");
    const kernel = asArrayBuffer(new Uint8Array(readFileSync(kernelPath!)));
    const use = async <T>(from: NodeImageSource, run: (host: NodeKernelHost) => Promise<T>) => {
      const host = new NodeKernelHost();
      try {
        await host.start({ from, kernel });
        return await run(host);
      } finally { await host.destroy(); }
    };
    try {
      const integrity = await use(await createRootfs(), host => internals(host).exportRootfsImageToFile(path));
      const checked = { file: path, integrity };
      const state = await use(checked, host => host.readFileFromVfs("/var/lib/persisted-state"));
      expect(new TextDecoder().decode(state!)).toBe("survives reboot\n");
      const file = openSync(path, "r+");
      try { writeSync(file, Uint8Array.of(0xff), 0, 1, integrity.length - 1); }
      finally { closeSync(file); }
      await expect(use(checked, async () => {})).rejects.toThrow("rootfs image is damaged");
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  });

  it("rejects export before initialization without starting a worker", async () => {
    const host = new NodeKernelHost();
    await expect(host.readFileFromVfs("/missing")).rejects.toThrow(
      "rootfs read requires an initialized kernel",
    );
    await expect(
      host.writeFileToVfs("/tmp/file", new Uint8Array([1])),
    ).rejects.toThrow("rootfs write requires an initialized kernel");
    await expect(internals(host).exportRootfsImage()).rejects.toThrow(
      "rootfs export requires an initialized kernel",
    );
    await expect(host.destroy()).resolves.toBeUndefined();
  });

  it.skipIf(!haveKernel)(
    "rejects a host-filesystem kernel because it has no VFS image",
    async () => {
      const host = new NodeKernelHost();
      try {
        await host.start({ from: "host", kernel: asArrayBuffer(new Uint8Array(readFileSync(kernelPath!))) });
        await expect(host.readFileFromVfs("/missing")).resolves.toBeNull();
        await expect(
          host.writeFileToVfs("/tmp/file", new Uint8Array([1])),
        ).rejects.toMatchObject({ errno: ERRNO.ENOENT });
        await expect(internals(host).exportRootfsImage()).rejects.toThrow(
          "rootfs export requires a VFS-backed kernel",
        );
      } finally {
        await host.destroy();
      }
    },
  );

  it.skipIf(!haveKernel)("has all or nothing of a file that is written meanwhile", async () => {
    const host = new NodeKernelHost();
    try {
      await host.start({
        from: await createRootfs(),
        kernel: asArrayBuffer(new Uint8Array(readFileSync(kernelPath!))),
      });
      // More than the kernel takes in one piece.
      const files = [11, 22, 33].map((byte) => ({ path: `/var/lib/${byte}`, bytes: new Uint8Array(3_000_001).fill(byte) }));
      const [before, during, after] = files.map(({ path, bytes }) => () => host.writeFileToVfs(path, bytes));
      const first = before!();
      const exporting = internals(host).exportRootfsImage();
      await Promise.all([first, during!()]);
      const image = readBack(await exporting);
      await after!();
      expect(readFile(image, files[0]!.path)).toEqual(files[0]!.bytes);
      for (const { path, bytes } of files.slice(1)) {
        expect(() => readFile(image, path)).toThrow("ENOENT");
        expect(await host.readFileFromVfs(path)).toEqual(bytes);
      }
    } finally {
      await host.destroy();
    }
  });

  it.skipIf(!haveKernel)(
    "transfers exact bytes, preserves lazy descriptors, and reboots from the export",
    async () => {
      const kernel = new Uint8Array(readFileSync(kernelPath!));
      const initialImage = await createRootfs();
      const first = new NodeKernelHost();
      let exported: Uint8Array;
      try {
        await first.start({ from: initialImage, kernel: asArrayBuffer(kernel) });
        const source = Buffer.from([0, 9, 8, 7, 6, 0]);
        await first.writeFileToVfs("/var/lib/ingested", source.subarray(1, -1), 0o620);
        await expect(
          first.readFileFromVfs("/var/lib/ingested"),
        ).resolves.toEqual(Uint8Array.of(9, 8, 7, 6));
        expect([...source]).toEqual([0, 9, 8, 7, 6, 0]);
        exported = await internals(first).exportRootfsImage();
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

      const rebooted = new NodeKernelHost();
      try {
        await rebooted.start({ from: exported, kernel: asArrayBuffer(kernel) });
        const afterReboot = await internals(rebooted).exportRootfsImage();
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
      const host = new NodeKernelHost();
      let restored: NodeKernelHost | undefined;
      try {
        await host.start({ from: await source.saveImage(), kernel, lazyFiles: { urlBase: `${origin}/original/` } });
        const { pid, exit } = await host.spawn(program, ["block-forever"], { stdin: "open" });
        let exited = false;
        void exit.then(() => { exited = true; });
        await host.writeFileToVfs("/state/live", new Uint8Array([1]));
        const result = await host.exportBootableImage(path);
        expect(result).toEqual({ length: statSync(path).size });
        expect(exited).toBe(false);
        expect(requests).toEqual([]);
        await host.writeFileToVfs("/state/live", new Uint8Array([2]));
        await expect(host.exportBootableImage(path)).rejects.toThrow(/EEXIST/);
        let restoredOutput = "";
        restored = new NodeKernelHost({
          onStdout: (_pid, bytes) => { restoredOutput += new TextDecoder().decode(bytes); },
        });
        await restored.start({ from: { file: path }, kernel, lazyFiles: { urlBase: `${origin}/new/` } });
        const guest = await restored.spawn("/bin/wasi-hello", ["wasi-hello"]);
        await expect(guest.exit).resolves.toBe(0);
        expect(restoredOutput).toBe("Hello from WASI\n");
        await expect(restored.readFileFromVfs("/state/live")).resolves.toEqual(new Uint8Array([1]));
        const lazyBytes = await restored.readFileFromVfs("/opt/deferred");
        expect(Buffer.from(lazyBytes ?? [])).toEqual(payload);
        const archiveBytes = await restored.readFileFromVfs("/opt/recipes/recipe.txt");
        expect(Buffer.from(archiveBytes ?? [])).toEqual(payload);
        expect(new Set(requests)).toEqual(new Set(["/original/assets/payload", "/original/assets/recipes.zip"]));
        await internals(host).terminateProcess(pid, 143);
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
      const host = new NodeKernelHost();
      try {
        await host.start({ from: await createRootfs(), kernel: asArrayBuffer(kernel) });
        let startedPid = -1;
        const exit = host.spawn(asArrayBuffer(program), ["block-forever"], {
          stdin: "open",
        }).then(({ pid, exit }) => {
          startedPid = pid;
          return exit;
        });
        for (let tries = 0; startedPid < 0 && tries < 100; tries += 1) {
          await new Promise((resolve) => setTimeout(resolve, 10));
        }
        expect(startedPid).toBeGreaterThan(0);

        await expect(internals(host).exportRootfsImage()).rejects.toThrow(
          "no live or tearing-down processes",
        );

        const terminating = internals(host).terminateProcess(startedPid, 143);
        await expect(internals(host).exportRootfsImage()).rejects.toThrow(
          "no live or tearing-down processes",
        );
        await terminating;
        await expect(exit).resolves.toBe(143);
        await expect(internals(host).exportRootfsImage()).resolves.toBeInstanceOf(Uint8Array);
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
        onStdout: (_pid, bytes) => {
          stdout += new TextDecoder().decode(bytes);
        },
      }, {
        onLazyDownload: () => {
          lazyDownloads += 1;
        },
      });
      try {
        await host.start({ from: rootfs, kernel: asArrayBuffer(kernel) });
        // The host copied the exact generation during init. Later caller
        // replacement must not affect sequential reuse, and each overlapping
        // launch must receive an independently transferable copy.
        programSource.fill(0);
        for (let invocation = 0; invocation < 2; invocation += 1) {
          await expect(host.spawn(
            asArrayBuffer(spawnSmoke),
            ["spawn-smoke", "/bin/exact-tool"],
          ).then(({ exit }) => exit)).resolves.toBe(0);
        }
        await expect(Promise.all([
          host.spawn(
            asArrayBuffer(spawnSmoke),
            ["spawn-smoke", "/bin/exact-tool"],
          ).then(({ exit }) => exit),
          host.spawn(
            asArrayBuffer(spawnSmoke),
            ["spawn-smoke", "/bin/exact-tool"],
          ).then(({ exit }) => exit),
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
    "exports a faithful image of the files a program changed",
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
      const host = new NodeKernelHost();
      try {
        await host.start({ from: baseImage, kernel: asArrayBuffer(kernel) });

        await host.writeFileToVfs("/var/lib/ingested", created, 0o620);
        await host.writeFileToVfs(
          "/var/lib/base-to-overwrite",
          new TextEncoder().encode("copy-on-written\n"),
          0o600,
        );

        exported = await internals(host).exportRootfsImage();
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
      const rebooted = new NodeKernelHost();
      try {
        await rebooted.start({ from: exported, kernel: asArrayBuffer(kernel) });
        const again = await internals(rebooted).exportRootfsImage();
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
        onStdout: (_pid, bytes) => {
          stdout += new TextDecoder().decode(bytes);
        },
      });
      try {
        await host.start({ from: rootfs, kernel: asArrayBuffer(kernel) });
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
        const { pid, exit } = await host.spawn(
          "/bin/wasi-hello",
          ["wasi-hello"],
        );
        expect(pid).toBeGreaterThan(0);
        await expect(exit).resolves.toBe(0);
        expect(stdout).toBe("Hello from WASI\n");
        await expect(
          host.spawn("/bin/missing", ["missing"]),
        ).rejects.toThrow("ENOENT: /bin/missing");
      } finally {
        await host.destroy();
      }
    },
  );
});
