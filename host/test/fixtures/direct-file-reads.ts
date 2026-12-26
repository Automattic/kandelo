import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { resolveBinary } from "../../src/binary-resolver";
import { nodeStorage } from "../../src/vfs/node-overlay-storage";
import { OverlayStorageFile } from "../../src/vfs/overlay-storage";

export const DIRECT_FILE_READS_SOURCE = new URL("./direct-file-reads.c", import.meta.url);

/** The files `direct-file-reads.c` reads. */
export function fillDirectFileReadsImage(image: KandeloImageFs, program: Uint8Array): void {
  const pattern = (length: number) =>
    Uint8Array.from({ length }, (_, offset) => Math.floor(offset / 253) + offset);
  for (const [path, mode] of [["/bin", 0o755], ["/tmp", 0o1777], ["/mnt", 0o755], ["/data", 0o755]] as const) image.mkdir(path, mode);
  image.writeFile("/bin/probe", program, 0o755);
  image.writeFile("/data/big", pattern(5 * 1024 * 1024 + 123), 0o644);
  image.writeFile("/data/changed", pattern(70_000), 0o644);
  image.mkdir("/data/many", 0o755);
  for (let n = 0; n < 300; n++) image.writeFile(`/data/many/file-${n}`, new Uint8Array(), 0o644);
  image.mkdir("/data/many/sub", 0o755);
  image.symlink("sub", "/data/many/link");
}

export const LAZY_FILE = {
  path: "/data/lazy",
  url: "https://fixtures.invalid/direct-file-reads/lazy",
  contents: "a file fetched on first use\n".repeat(5000),
};

/**
 * The same files as a boot image (`image`) and as a disposable volume
 * (`volume`), in `directory`.
 */
export async function buildDirectFileReadsStorage(directory: string, program: Uint8Array) {
  const created = KandeloImageFs.create();
  fillDirectFileReadsImage(created, program);
  const image = await created.saveImage();
  writeFileSync(join(directory, "image"), image);

  const module = readFileSync(resolveBinary("kandelo_image_module_positioned32.wasm"));
  const volumeIdentity = Buffer.alloc(32, 0x51);
  const filesystem = KandeloImageFs.createPositioned(module);
  const target = OverlayStorageFile.open(nodeStorage(directory), "volume");
  try {
    fillDirectFileReadsImage(filesystem, program);
    filesystem.stageKifsV3To(target, 65536, volumeIdentity);
  } finally { target.close(); filesystem.reset(); }
  return { image, volumeIdentity: volumeIdentity.toString("hex") };
}
