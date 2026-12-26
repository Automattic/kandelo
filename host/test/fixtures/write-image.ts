import { closeSync, openSync, writeSync } from "node:fs";
import type { KandeloImageFs } from "../../../images/vfs/lib/kandelo-image-fs";

/** Write the tree as an image file, a part at a time. */
export function writeImageFile(filesystem: KandeloImageFs, path: string): void {
  const file = openSync(path, "w");
  try { for (const part of filesystem.exportImageChunks()) writeSync(file, part); }
  finally { closeSync(file); }
}
