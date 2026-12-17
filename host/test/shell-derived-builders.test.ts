/**
 * Products derived from the package shell: the native builders' headroom
 * gate, and the snapshot a derived-image build guest (WordPress preinstall)
 * boots from.
 */
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  loadShellBaseFileSystemFromImage,
  PACKAGE_ROOTFS_SHELL_COMPOSITION,
  saveShellDerivedBuildGuestSnapshot,
} from "../../images/vfs/scripts/package-shell-vfs-build";
import { ABI_VERSION } from "../src/generated/abi";
import type { ZipEntry } from "../src/vfs/zip";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { EXPERIMENTAL_TERMINAL_SESSION_PATH } from "../../web-libs/kandelo-session/src/experimental-terminal-session";

const MiB = 1024 * 1024;
const DEMO_CONFIG_PATH = "/etc/kandelo/demo.json";
const TERMINAL_SESSION_SOURCE = join(import.meta.dirname, "../../images/rootfs/etc/kandelo/experimental-terminal-session.json");
const SOURCE_DEMO_CONFIG = '{"version":1,"profiles":{"shell":{}}}\n';

function writeFile(fs: KandeloImageFs, path: string, text: string): void {
  fs.writeFile(path, new TextEncoder().encode(text), 0o644);
}

function readFile(fs: KandeloImageFs, path: string): string {
  return new TextDecoder().decode(fs.readFile(path));
}

function lazyArchiveEntry(): ZipEntry {
  return {
    fileName: "usr/share/demo/archive.txt",
    fileNameBytes: new TextEncoder().encode("usr/share/demo/archive.txt"),
    compressedSize: 10,
    uncompressedSize: 4096,
    compressionMethod: 8,
    localHeaderOffset: 0,
    mode: 0o644,
    isDirectory: false,
    isSymlink: false,
    externalAttrs: 0,
    creatorOS: 3,
  };
}

/**
 * A source image, written by the producer that writes the shipped bases.
 *
 * Activation cohorts are covered where they are produced and checked: the
 * module's own suite and `kandelo-image-fs.test.ts`.
 */
async function sourceImage(
  byteLength: number,
  maxByteLength: number,
): Promise<Uint8Array> {
  const fs = KandeloImageFs.create();
  fs.setImageCapacity(maxByteLength);
  writeFile(fs, "/ordinary.txt", "preserved contents");
  fs.mkdir("/etc", 0o755);
  fs.mkdir("/etc/kandelo", 0o755);
  writeFile(fs, DEMO_CONFIG_PATH, SOURCE_DEMO_CONFIG);
  // The package shell's loader requires the rootfs terminal session.
  writeFile(fs, EXPERIMENTAL_TERMINAL_SESSION_PATH, readFileSync(TERMINAL_SESSION_SOURCE, "utf8"));
  // The parent first: the module does not create a deferred file's parents,
  // where the writer this fixture used to use did.
  fs.mkdir("/bin", 0o755);
  fs.registerLazyFile(
    "/bin/lazy-tool",
    "https://example.invalid/lazy-tool.wasm",
    123_456,
    0o755,
  );
  // The archive declares its raw byte length, as every real builder does. The
  // loader refuses an archive without one, so a fixture that omitted the
  // length would be testing the refusal rather than the capacity change it is
  // named for.
  fs.registerLazyArchive({
    url: "https://example.invalid/demo.zip",
    entries: [lazyArchiveEntry()],
    mountPrefix: "/",
    integrity: { sha256: "d".repeat(64), bytes: 5_000 },
  });
  return fs.saveImage({
    metadata: {
      version: 1,
      kernelAbi: ABI_VERSION,
      createdBy: "shell-derived-builders.test/source",
      capacity: { maxByteLength },
      shellComposition: PACKAGE_ROOTFS_SHELL_COMPOSITION,
    },
  });
}

function expectContentsPreserved(fs: KandeloImageFs): void {
  expect(readFile(fs, "/ordinary.txt")).toBe("preserved contents");
  expect(fs.stat("/bin/lazy-tool").size).toBe(123_456);
  expect(fs.stat("/bin/lazy-tool").mode & 0o777).toBe(0o755);
  // A deferred file keeps its REAL length and stays deferred across the load.
  // The URL is deliberately not asserted: it lives in the payload the kernel
  // carries without reading, and this bridge does not read it either -- the
  // property that matters to a builder is that the file is still described
  // rather than silently made empty or made resident.
  expect(fs.isPathDeferred("/bin/lazy-tool")).toBe(true);
  expect(fs.stat("/usr/share/demo/archive.txt").size).toBe(4096);
  expect(fs.isPathDeferred("/usr/share/demo/archive.txt")).toBe(true);
}

describe("shell-derived products", () => {
  it("routes every shell-derived product builder through the headroom gate", () => {
    const scriptsDir = join(import.meta.dirname, "../../images/vfs/scripts");
    const builders = readdirSync(scriptsDir)
      .filter((name) => name.startsWith("build-") && name.endsWith("-vfs-image.ts"))
      .filter((name) =>
        /loadShellBaseFileSystem(?:FromImage)?\(/.test(
          readFileSync(join(scriptsDir, name), "utf8"),
        )
      )
      .sort();

    expect(builders).toEqual([]);
    const nativeBuilders = {
      lamp: "build-lamp-vfs-image.sh",
      "nginx-vfs": "build-nginx-vfs-image.sh",
      "nginx-php-vfs": "build-nginx-php-vfs-image.sh",
      "nginx-python-vfs": "build-nginx-python-vfs-image.sh",
      wordpress: "build-wp-vfs-image.sh",
    };
    for (const wrapper of Object.values(nativeBuilders)) {
      expect(readFileSync(join(scriptsDir, wrapper), "utf8")).toContain("--shell-derived");
    }

    const packageRegistry = join(import.meta.dirname, "../../packages/registry");
    const packageNames = [
      "lamp",
      "nginx-php-vfs",
      "nginx-python-vfs",
      "nginx-vfs",
      "wordpress",
    ] as const;
    const shellDerivedRevisions = Object.fromEntries(packageNames.map((name) => {
      const build = readFileSync(join(packageRegistry, name, "build.toml"), "utf8");
      const revision = /^revision\s*=\s*([1-9][0-9]*)$/m.exec(build);
      expect(revision, `${name} revision`).not.toBeNull();
      expect(build, `${name} authored commit`).toMatch(
        /^commit\s*=\s*"UNPUBLISHED"$/m,
      );
      for (const input of [
        Object.hasOwn(nativeBuilders, name) ? "cargo:xtask" : "images/vfs/scripts/package-shell-vfs-build.ts",
        "web-libs/kandelo-session/src/demo-config.ts",
      ]) {
        expect(build, `${name} cache input`).toContain(`"${input}"`);
      }
      return [name, Number(revision![1])] as const;
    }));
    const minimumRevisions = {
      lamp: 19,
      "nginx-php-vfs": 10,
      "nginx-python-vfs": 5,
      "nginx-vfs": 9,
      wordpress: 20,
    };
    for (const [name, minimum] of Object.entries(minimumRevisions)) {
      expect(shellDerivedRevisions[name], `${name} headroom-gate revision`).toBeGreaterThanOrEqual(minimum);
    }
  });

  it("serializes a transient derived-image build guest without mutating the live image", async () => {
    const image = await sourceImage(4 * MiB, 8 * MiB);
    const fs = await loadShellBaseFileSystemFromImage(image, 8 * MiB);
    const metadataBefore = fs.getImageMetadata();

    const snapshot = await saveShellDerivedBuildGuestSnapshot(fs);

    // Serializing must not disturb the live tree. Asserted through what the
    // tree still SAYS rather than through a list of pending archives, because
    // a snapshot that quietly materialised a deferred file, dropped its
    // metadata, or changed its capacity would show up in exactly these.
    expect(fs.getImageMetadata()).toEqual(metadataBefore);
    expectContentsPreserved(fs);

    // And the snapshot is a loadable image carrying the same tree.
    const restored = KandeloImageFs.create();
    restored.loadImage(snapshot);
    expectContentsPreserved(restored);
  });

});
