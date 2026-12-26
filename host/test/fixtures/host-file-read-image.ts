import { readFileSync } from "node:fs";
import { join } from "node:path";
import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";
import { writeImageFile } from "./write-image";
import { persistenceOverwriteProgramPath } from "./persistence-overwrite-program";

export function hostFileReadImage(directory: string) {
  const filesystem = KandeloImageFs.create();
  const program = new Uint8Array(readFileSync(persistenceOverwriteProgramPath));
  const value = Uint8Array.from({ length: 257 }, (_, index) => index % 251);
  const large = Uint8Array.from({ length: 2051 }, (_, index) => (index + 17) % 251);
  filesystem.setImageCapacity(64 * 1024 * 1024);
  filesystem.mkdir("/bin", 0o755);
  filesystem.mkdir("/proc", 0o755);
  filesystem.writeFile("/bin/probe", program, 0o755);
  filesystem.writeFile("/value", value);
  filesystem.writeFile("/large", large);
  filesystem.writeFile("/empty", new Uint8Array(0));
  filesystem.writeFile("/state", new TextEncoder().encode("abcdefgh"));
  filesystem.symlink("value", "/a");
  filesystem.symlink("large", "/blocked");
  const path = join(directory, "read-base.img");
  writeImageFile(filesystem, path);
  return { path, value, large, program };
}
