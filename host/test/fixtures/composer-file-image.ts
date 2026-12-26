import { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

export function composerFileImage(length: number): Uint8Array {
  const filesystem = KandeloImageFs.create();
  filesystem.setImageCapacity(128 * 1024 * 1024);
  filesystem.mkdir("/etc", 0o755);
  filesystem.writeFile("/etc/php.ini", new Uint8Array(length), 0o644);
  return filesystem.exportImage();
}
