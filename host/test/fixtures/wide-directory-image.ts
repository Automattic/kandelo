import { createHash } from "node:crypto";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

export function wideDirectoryImage(): {
  image: Uint8Array;
  rootEntries: number;
  samplePath: string;
  sha256: string;
} {
  const filesystem = KandeloImageFs.create();
  filesystem.setImageCapacity(512 * 1024 * 1024);
  filesystem.setExportTimestamp(0);
  const suffix = "n".repeat(200);
  for (let index = 1023; index >= 0; index--) {
    const path = `/d${index.toString().padStart(4, "0")}-${suffix}`;
    filesystem.mkdir(path, 0o751);
    filesystem.writeFile(`${path}/file`, new TextEncoder().encode("payload"), 0o640);
  }
  for (let index = 8191; index >= 0; index--) {
    filesystem.writeFile(`/f${index.toString().padStart(4, "0")}-${suffix}`, new Uint8Array(0));
  }
  const image = filesystem.exportImage();
  return { image, rootEntries: 9216, samplePath: `/d1023-${suffix}/file`,
    sha256: createHash("sha256").update(image).digest("hex") };
}
