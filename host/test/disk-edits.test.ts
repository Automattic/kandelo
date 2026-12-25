/**
 * A new computer's disk is its image itself, so the page's changes are made
 * through the kernel. The result must be what the page made in memory.
 */
import { describe, expect, it } from "vitest";
import { recordDiskEdits, applyDiskEdits } from "../../apps/browser-demos/pages/kandelo/kernel-host/disk-edits";
import { ensureDirRecursive, writeVfsFile } from "../src/vfs/image-helpers";
import { KandeloImageFs } from "../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../src/binary-resolver";
import { NodeKernelHost } from "../src/node-kernel-host";
import { readFileSync } from "node:fs";

const encode = (text: string) => new TextEncoder().encode(text);

function image(): KandeloImageFs {
  const filesystem = KandeloImageFs.create();
  ensureDirRecursive(filesystem, "/etc/app");
  filesystem.writeFile("/etc/app/config", encode("a longer line than the new one\n"), 0o640);
  filesystem.chown("/etc/app/config", 5, 6);
  filesystem.symlink("config", "/etc/app/link");
  ensureDirRecursive(filesystem, "/home");
  filesystem.mkdir("/home/same", 0o755);
  return filesystem;
}

function change(filesystem: KandeloImageFs): void {
  writeVfsFile(filesystem, "/etc/app/config", "short\n");
  ensureDirRecursive(filesystem, "/var/lib/new/deep");
  filesystem.chown("/var/lib/new/deep", 1000, 1001);
  filesystem.chmod("/var/lib/new/deep", 0o1770);
  writeVfsFile(filesystem, "/var/lib/new/deep/file", "#!/bin/sh\n", 0o755);
  writeVfsFile(filesystem, "/var/lib/new/empty", "");
  // Already so.
  filesystem.chmod("/home/same", 0o755);
}

const changed = ["/etc/app/config", "/var", "/var/lib", "/var/lib/new", "/var/lib/new/deep",
  "/var/lib/new/deep/file", "/var/lib/new/empty"];

describe("changes to a new disk", () => {
  it("makes the same files through the kernel, however often", async () => {
    const source = image();
    const rootfsImage = source.saveImage();
    const recorder = recordDiskEdits(source);
    change(recorder.image);
    const edits = recorder.edits();
    expect(edits.map(edit => edit.path)).toEqual(changed);

    const kernel = new NodeKernelHost({ rootfsImage: await rootfsImage });
    try {
      await kernel.init(Uint8Array.from(readFileSync(resolveBinary("kernel.wasm"))).buffer);
      for (let attempt = 0; attempt < 2; attempt++) {
        await applyDiskEdits(kernel, edits);
        for (const path of [...changed, "/home/same", "/etc/app/link"]) {
          const { mode, uid, gid } = source.stat(path);
          expect(await kernel.statVfsPath(path), path).toMatchObject({ mode, uid, gid });
        }
        for (const path of changed.filter(path => /config|file|empty/.test(path))) {
          expect(await kernel.readFileFromVfs(path), path).toEqual(source.readFile(path));
        }
      }
    } finally { await kernel.destroy(); }
  });

  it("records nothing when the page changes nothing", () => {
    const recorder = recordDiskEdits(image());
    expect(recorder.image.readFile("/etc/app/config").length).toBeGreaterThan(0);
    recorder.image.chmod("/home/same", 0o755);
    expect(recorder.edits()).toEqual([]);
  });

  it("refuses a change that it cannot make on the disk", () => {
    const { image: watched } = recordDiskEdits(image());
    expect(() => watched.symlink("config", "/etc/app/other")).toThrow("cannot be recorded through symlink");
    expect(() => watched.unlink("/etc/app/config")).toThrow("cannot be recorded through unlink");
    expect(() => watched.registerLazyFile("/etc/app/later", "later", 1, 0o644, "ab".repeat(32)))
      .toThrow("cannot be recorded through registerLazyFile");
    expect(() => watched.chown("/etc/app/config", 1, 1)).toThrow("cannot give /etc/app/config an owner");
  });
});
