import { closeSync, mkdtempSync, openSync, readFileSync, rmSync, statSync, writeSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it } from "vitest";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { NodeKernelHost, internals } from "../src/node-kernel-host";
import { buildKifsGuestFixture, capacityProgram, kifsGuestPath, kifsGuestProgram, kifsGuestSuccess } from "./fixtures/kifs-v3-guest";

import { readSavedShellPrograms, shellWorkloadCount, stagePartialShell } from "./fixtures/kifs-v3-shell";

it("boots a Kandelo disk exported from a saved computer", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-portable-"));
  const fixture = buildKifsGuestFixture(directory);
  const { kernel } = readSavedShellPrograms(capacityProgram);
  const kernelBytes = Uint8Array.from(kernel).buffer;
  const path = join(directory, "snapshot.kandelo-disk");
  const source = new NodeKernelHost();
  const restored = new NodeKernelHost();
  try {
    await internals(source).start({
      from: { file: fixture.path },
      kernel: kernelBytes,
      lazyFiles: { closedAssets: fixture.assets },
      savedComputer: { name: join(directory, "computer") },
    });
    await source.writeFileToVfs("/opt/captured", new Uint8Array([7]));
    const exported = await source.exportBootableImage(path);
    expect(exported.length).toBe(statSync(path).size);
    await source.writeFileToVfs("/opt/captured", new Uint8Array([8]));
    await internals(restored).start({
      from: { file: path },
      kernel: kernelBytes,
      lazyFiles: { closedAssets: fixture.assets },
    });
    await expect(restored.readFileFromVfs("/opt/captured")).resolves.toEqual(new Uint8Array([7]));
    const member = await restored.readFileFromVfs("/opt/deferred/member");
    expect(new TextDecoder().decode(member ?? undefined)).toBe("deferred KIFS guest file\n");
    expect(await internals(restored).statVfsPath("/opt/kifs-guest/link")).not.toBeNull();
  } finally {
    await Promise.all([source.destroy(), restored.destroy()]);
    rmSync(directory, { recursive: true, force: true });
  }
});

it("preserves guest file and directory identities across namespace changes and restart on a saved Node computer", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-v3-guest-"));
  try {
    const fixture = buildKifsGuestFixture(directory);
    const inputs = readSavedShellPrograms(capacityProgram);
    const kernel = Uint8Array.from(inputs.kernel).buffer;
    const snapshot = join(directory, "snapshot.kifs");
    // The computer's disk has an identity. What it exports is an image, which
    // another computer starts from.
    const boot = async (path: string, ...args: string[]) => {
      const output: string[] = [];
      const decoder = new TextDecoder();
      const host = new NodeKernelHost({
        onStdout: (_pid, bytes) => output.push(decoder.decode(bytes)),
        onStderr: (_pid, bytes) => output.push(decoder.decode(bytes)),
      }, {
        exchange: { activation: "off" },
      });
      try {
        await internals(host).start({
          from: { file: path },
          kernel,
          lazyFiles: { closedAssets: fixture.assets },
          savedComputer: { name: join(directory, path === snapshot ? "copy" : "computer") },
        });
        if (args[0] === "snapshot") {
          const exported = await internals(host).exportRootfsImageToFile(snapshot);
          expect(exported.length).toBe(statSync(snapshot).size);
          expect(Buffer.from(await internals(host).exportRootfsImage())).toEqual(readFileSync(snapshot));
        } else {
          const { exit } = await host.spawn(kifsGuestPath, [kifsGuestPath, ...args], { uid: 0, gid: 0 });
          const status = await exit;
          expect(status, output.join("")).toBe(0);
        }
      } finally {
        await host.destroy();
      }
      expect(host.getPersistenceShutdownFailure()).toBeNull();
      return output.join("").trim();
    };
    const created = await boot(fixture.path, "create");
    expect(created).toContain(kifsGuestSuccess);
    expect(created).toContain("KIFS v3 guest directory descriptors passed");
    const inode = created.match(/^KIFS v3 guest persisted inode ([0-9]+)$/m)?.[1];
    if (inode === undefined) {
      throw new Error(`Missing guest inode from create run: ${created}`);
    }
    await boot(fixture.path, "snapshot");
    for (const path of [snapshot, fixture.path]) {
      expect(await boot(path, "verify", inode)).toBe(`KIFS v3 guest verified attributes of linked inode ${inode}`);
    }
    console.info("KIFS v3 Node guest", { imageSha256: fixture.sha256, imageBytes: fixture.image.length, inode });
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}, 120_000);

it("reports the native allocation of a far-offset write on a Node directory mount", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-host-blocks-"));
  try {
    const { kernel } = readSavedShellPrograms(capacityProgram);
    const nativePath = join(directory, "sparse");
    const fd = openSync(nativePath, "wx");
    try {
      writeSync(fd, new Uint8Array([9]), 0, 1, 1024 * 1024);
    } finally {
      closeSync(fd);
    }
    const native = statSync(nativePath, { bigint: true });
    const image = KandeloImageFs.create();
    let rootfsImage: Uint8Array;
    try {
      image.ensureDirRecursive(kifsGuestPath);
      image.writeFile(kifsGuestPath, readFileSync(kifsGuestProgram), 0o755);
      rootfsImage = await image.saveImage();
    } finally {
      image.reset();
    }
    const host = new NodeKernelHost({
      extraMounts: [{ mountPoint: "/foreign", hostPath: directory }],
    });
    try {
      await host.start({ from: rootfsImage, kernel: Uint8Array.from(kernel).buffer });
      const { exit } = await host.spawn(kifsGuestPath, [
        kifsGuestPath, "native-blocks", "/foreign/sparse",
        String(native.blksize), String(native.blocks),
      ], { uid: 0, gid: 0 });
      expect(await exit).toBe(0);
    } finally {
      await host.destroy();
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}, 30_000);

const count = shellWorkloadCount();
it.skipIf(count === undefined)("creates small files on a 1 GiB staged package shell and reopens it", async () => {
  const directory = mkdtempSync(join(tmpdir(), "kandelo-kifs-shell-"));
  try {
    const fixture = stagePartialShell(directory);
    const initialBytes = statSync(fixture.path).size;
    const inputs = readSavedShellPrograms(capacityProgram);
    const kernel = Uint8Array.from(inputs.kernel).buffer;
    const program = Uint8Array.from(inputs.guest).buffer;
    const snapshot = join(directory, "snapshot.kifs");
    for (const round of ["create", "restart", "snapshot"]) {
      const initial = round === "create";
      const path = round === "snapshot" ? snapshot : fixture.path;
      const decoder = new TextDecoder();
      let output = "";
      const write = (_pid: number, bytes: Uint8Array) => { output += decoder.decode(bytes); };
      const host = new NodeKernelHost({
        onStdout: write,
        onStderr: write,
      }, {
        exchange: { activation: "off" },
      });
      try {
        const start = performance.now();
        await host.start({
          from: { file: path },
          kernel,
          savedComputer: { name: join(directory, round === "snapshot" ? "copy" : "computer") },
        });
        const bootMs = performance.now() - start;
        const bootPages = await internals(host).getKernelMemoryPages();
        if (round === "restart") {
          const started = performance.now();
          const result = await internals(host).exportRootfsImageToFile(snapshot);
          console.info("KIFS shell snapshot", { bytes: result.length, imageSha256: result.imageSha256,
            compactMs: performance.now() - started, pages: await internals(host).getKernelMemoryPages() });
        }
        const running = performance.now();
        const last = `/home/capacity-test/entry-${String(count! - 1).padStart(8, "0")}`;
        const status = initial
          ? await (await host.spawn(program, ["kifs-capacity", "entries", "/home", String(count)], { uid: 0, gid: 0 })).exit
          : await (await host.spawn("/bin/bash", ["bash", "--noprofile", "--norc", "-c",
            'test -s "$1" && test -s /home/capacity-test/entry-00000000 && echo restart-passed', "bash", last])).exit;
        expect(status, output).toBe(0);
        expect(output).toContain(initial ? `capacity entries=${count} ` : "restart-passed");
        console.info("KIFS shell capacity", { round, source: fixture.source, initialBytes, output: output.trim(),
          bootMs, bootPages, workloadMs: performance.now() - running, finalPages: await internals(host).getKernelMemoryPages() });
      } finally {
        await host.destroy();
      }
      expect(host.getPersistenceShutdownFailure()).toBeNull();
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}, 40 * 60_000);
