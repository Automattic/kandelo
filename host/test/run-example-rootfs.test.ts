import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { zstdCompressSync } from "node:zlib";
import { afterEach, describe, expect, it, vi } from "vitest";

import { resolveBinary, tryResolveBinaries } from "../src/binary-resolver";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { prepareCheckedPersistentRunExampleRootfs, prepareDefaultRunExampleRootfs, preparePersistentRunExampleRootfs, prepareRunExampleRootfs } from "../../examples/run-example-rootfs";
import { NodeImageReader } from "../src/vfs/node-image-reader";

vi.mock("../src/binary-resolver", () => ({ resolveBinary: vi.fn(), tryResolveBinaries: vi.fn() }));
const directories: string[] = [];

afterEach(() => {
  vi.resetAllMocks();
  vi.unstubAllGlobals();
  for (const directory of directories.splice(0)) {
    rmSync(directory, { recursive: true, force: true });
  }
});

async function imageWithSources(sources: Array<{ url: string; size: number }>) {
  const fs = KandeloImageFs.create();
  fs.mkdir("/bin", 0o755);
  sources.forEach(({ url, size }, index) => {
    fs.registerLazyFile(`/bin/tool-${index}`, url, size, 0o755);
  });
  return fs.saveImage();
}

describe("isolated runner rootfs transport", () => {
  it("builds a checked conformance base with the real Rust writer", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-runner-checked-image-"));
    directories.push(directory);
    const fixture = join(directory, "fixture");
    mkdirSync(fixture);
    writeFileSync(join(fixture, "state"), "fixture state");
    const modulePath = new URL("../../local-binaries/kandelo_image_module_positioned32.wasm", import.meta.url);
    vi.mocked(tryResolveBinaries).mockReturnValue([fileURLToPath(modulePath)]);
    const base = await imageWithSources([]);
    const saved = await prepareCheckedPersistentRunExampleRootfs(base, fixture, join(directory, "base.img"));
    const reader = NodeImageReader.open(saved.rootfsImageFile, undefined, true);
    const filesystem = KandeloImageFs.createFromPositionedImage(new Uint8Array(readFileSync(modulePath)), reader.length,
      (offset, destination) => reader.readAt(offset, destination), saved.rootfsPersistentImageBinding);
    try {
      expect(new TextDecoder().decode(filesystem.readFile("/var/lib/kandelo-tests/runner/state"))).toBe("fixture state");
      expect(saved.rootfsPersistentImageBinding.dataCachePages).toBe(2);
      expect(saved.rootfsPersistentImageBinding.indexCachePages).toBe(2);
      const logicalLength = KandeloImageFs.inspectPersistentImage(new Uint8Array(readFileSync(modulePath)), reader.length,
        (offset, destination) => reader.readAt(offset, destination), saved.rootfsPersistentImageBinding.identitySha256);
      expect(logicalLength).toBeLessThan(reader.length);
    } finally { filesystem.reset(); reader.close(); }
  });

  it("seeds a persistent fixture into the image and rejects host symlinks", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-runner-persistent-image-"));
    directories.push(directory);
    mkdirSync(join(directory, "work"));
    writeFileSync(join(directory, "work", "test.wasm"), Uint8Array.of(0, 97, 115, 109), { mode: 0o755 });
    const base = await imageWithSources([]);
    const derived = await preparePersistentRunExampleRootfs(base, directory);
    const filesystem = KandeloImageFs.create();
    filesystem.loadImage(derived);
    expect(filesystem.readFile("/var/lib/kandelo-tests/runner/work/test.wasm")).toEqual(Uint8Array.of(0, 97, 115, 109));
    expect(filesystem.stat("/var/lib/kandelo-tests/runner/work/test.wasm").mode & 0o777).toBe(0o755);
    symlinkSync(join(directory, "work"), join(directory, "linked"));
    await expect(preparePersistentRunExampleRootfs(base, directory)).rejects.toThrow(/unsupported entry/);
  });

  it("reads transport hints without constructing shared memory", async () => {
    const image = await imageWithSources([
      { url: "binaries/programs/wasm32/bash/bash.wasm", size: 4 },
    ]);
    vi.stubGlobal("SharedArrayBuffer", class {
      constructor() { throw new Error("main-thread VFS allocation"); }
    });
    expect(KandeloImageFs.readImageLazyFileSources(image)).toEqual([
      { url: "binaries/programs/wasm32/bash/bash.wasm", size: 4 },
    ]);
  });

  it("accepts an image with no deferred files without package resolution", async () => {
    const image = await imageWithSources([]);
    expect(prepareRunExampleRootfs(image).rootfsLazyAssets).toEqual([]);
    expect(tryResolveBinaries).not.toHaveBeenCalled();
  });

  it("resolves the image module with the default rootfs artifacts", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-runner-resolved-image-"));
    directories.push(directory);
    const image = await imageWithSources([]);
    const imagePath = join(directory, "rootfs.kandelo-disk");
    writeFileSync(imagePath, image);
    const modulePath = fileURLToPath(new URL("../../local-binaries/kandelo_image_module32.wasm", import.meta.url));
    vi.mocked(resolveBinary).mockImplementation((request) => {
      if (request === "programs/rootfs.kandelo-disk") return imagePath;
      if (request === "kandelo_image_module32.wasm") return modulePath;
      throw new Error(`Unexpected artifact request: ${request}`);
    });

    expect(prepareDefaultRunExampleRootfs().rootfsImage).toEqual(image);
    expect(resolveBinary).toHaveBeenCalledWith("kandelo_image_module32.wasm");
  });

  it.each([false, true])("binds local bytes once per URL (compressed=%s)", async (compressed) => {
    const bytes = new Uint8Array([0, 97, 115, 109]);
    const directory = mkdtempSync(join(tmpdir(), "kandelo-runner-assets-"));
    directories.push(directory);
    const path = join(directory, "bash.wasm");
    writeFileSync(path, bytes);
    vi.mocked(tryResolveBinaries).mockReturnValue([path]);
    const url = "binaries/programs/wasm32/bash/bash.wasm";
    const image = await imageWithSources([{ url, size: 4 }, { url, size: 4 }]);
    const supplied = compressed ? new Uint8Array(zstdCompressSync(image)) : image;
    const prepared = prepareRunExampleRootfs(supplied);

    expect(tryResolveBinaries).toHaveBeenCalledWith(["programs/wasm32/bash/bash.wasm"]);
    expect(prepared.rootfsLazyAssets).toEqual([{
      url: "https://kandelo-runner.invalid/binaries/programs/wasm32/bash/bash.wasm",
      size: 4,
      sha256: createHash("sha256").update(bytes).digest("hex"),
      bytes,
    }]);
    expect(prepared.rootfsImage).toEqual(supplied);
    expect(prepared.rootfsImage).not.toBe(supplied);
    expect(KandeloImageFs.readImageLazyFileSources(prepared.rootfsImage)).toEqual([
      { url, size: 4 }, { url, size: 4 },
    ]);
  });

  it("fails before boot when the local package artifact is absent", async () => {
    vi.mocked(tryResolveBinaries).mockReturnValue([null]);
    const image = await imageWithSources([
      { url: "binaries/programs/wasm32/bash/bash.wasm", size: 4 },
    ]);
    expect(() => prepareRunExampleRootfs(image)).toThrow(/lazy artifact is missing/);
  });

  it("rejects an image paired with a different artifact size", async () => {
    const directory = mkdtempSync(join(tmpdir(), "kandelo-runner-assets-"));
    directories.push(directory);
    const path = join(directory, "bash.wasm");
    writeFileSync(path, new Uint8Array([0, 97, 115, 109]));
    vi.mocked(tryResolveBinaries).mockReturnValue([path]);
    const image = await imageWithSources([
      { url: "binaries/programs/wasm32/bash/bash.wasm", size: 5 },
    ]);
    expect(() => prepareRunExampleRootfs(image)).toThrow(/artifact size mismatch/);
  });

  it.each([
    "binaries/programs/wasm32/../../host-file",
    "file:///bin/bash",
    "https://example.com/bash.wasm",
  ])("rejects unsupported transport %s before resolving artifacts", async (url) => {
    const image = await imageWithSources([{ url, size: 4 }]);
    expect(() => prepareRunExampleRootfs(image)).toThrow(/unsupported lazy file URL/);
    expect(tryResolveBinaries).not.toHaveBeenCalled();
  });

  it("rejects conflicting declarations for one transport", async () => {
    const url = "binaries/programs/wasm32/bash/bash.wasm";
    const image = await imageWithSources([{ url, size: 4 }, { url, size: 5 }]);
    expect(() => prepareRunExampleRootfs(image)).toThrow(/conflicting sizes/);
    expect(tryResolveBinaries).not.toHaveBeenCalled();
  });

  it("rejects an oversized closure before retaining artifact bytes", async () => {
    const image = await imageWithSources([
      { url: "binaries/programs/wasm32/bash/bash.wasm", size: 512 * 1024 * 1024 + 1 },
    ]);
    expect(() => prepareRunExampleRootfs(image)).toThrow(/transport budget/);
    expect(tryResolveBinaries).not.toHaveBeenCalled();
  });
});
