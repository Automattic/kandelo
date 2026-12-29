import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { writeImageFile } from "./write-image";
import { BROWSER_MITM_CA_BUNDLE_PATH } from "../../web/src/networking/browser-mitm-ca-env";

export const PERSISTENT_BOOTSTRAP_CERTIFICATE_URL = "https://example.invalid/old-platform-ca";

/** Where 32 KiB from the middle of `content` are in a disk or image: an extent holds at least that much. */
export function persistentColdPayloadRange(path: string, content: Uint8Array): { start: number; end: number } {
  const disk = readFileSync(path);
  const start = disk.indexOf(content.subarray(32 * 4096, 40 * 4096), Math.floor(disk.length / 4));
  if (start < 0) throw new Error("could not locate the contents of a file on its disk");
  return { start, end: start + 8 * 4096 };
}

export async function persistentBaseFixture(directory: string, contentBytes = 512 * 1024 + 17,
  bootstrapSource?: "resident" | "deferred", capacityBytes?: number): Promise<{
  path: string; content: Uint8Array;
}> {
  const filesystem = KandeloImageFs.create();
  if (capacityBytes !== undefined) filesystem.setImageCapacity(capacityBytes);
  filesystem.mkdir("/home", 0o755);
  filesystem.mkdirWithOwner("/home/maker", 0o755, 1000, 1000);
  filesystem.mkdir("/root", 0o700);
  filesystem.mkdir("/srv", 0o755);
  const content = new Uint8Array(contentBytes);
  for (let index = 0; index < content.length; index++) content[index] = index % 251;
  filesystem.writeFile("/state", new TextEncoder().encode("original"), 0o640);
  filesystem.writeFile("/large", content, 0o600);
  filesystem.symlink("/state", "/link");
  filesystem.ensureDirRecursive(BROWSER_MITM_CA_BUNDLE_PATH);
  if (bootstrapSource !== undefined) {
    const old = new TextEncoder().encode("old image-owned certificate");
    if (bootstrapSource === "resident") filesystem.writeFile(BROWSER_MITM_CA_BUNDLE_PATH, old, 0o444);
    else filesystem.registerLazyFile(BROWSER_MITM_CA_BUNDLE_PATH, PERSISTENT_BOOTSTRAP_CERTIFICATE_URL,
      old.length, 0o444, createHash("sha256").update(old).digest("hex"));
  }
  const path = join(directory, "persistent.img");
  writeImageFile(filesystem, path);
  return { path, content };
}
